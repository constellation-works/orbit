//! The owner's landing of a claimed candidate.
//!
//! Direct fast-forward landings retain a landing intent naming the handoff and
//! task before `main` moves; a diverged branch records none [ORB-13894]. PR
//! reconciliation settles external state before stopping mismatches. Conflicting
//! or stale bases stop repairable [ORB-14261]. Owed hosted checks gate merging
//! on explicit success [ORB-15677] [ORB-15812]. Failed checks classify from job
//! logs (inherited -> update branch, surviving on green tip -> one repair
//! [ORB-16322], transient -> retry budget, candidate -> requeue [ORB-15956]);
//! unreadable evidence spends nothing, branch updates verify against the merged
//! base [ORB-15970], and cached heads require a fresh base fetch [ORB-15976].

mod held_task;
mod log_read;

use HandoffLandingStep::{Complete, PublishIntent, ResolveIntent, Stop, StopForRequeue};
use orbit_common::{Env, OrbitError};
use orbit_engine::git::Integrator;
use orbit_engine::test_support::handoff_land;
use orbit_engine::test_support::impl_test_host;
use orbit_engine::test_support::{with_prerequisite_clock, with_vcs_retry_wait};
use orbit_engine::{
    BaseSyncMode, CandidateCheckout, DispatchError, HandoffLandingContext, HandoffLandingStep,
    HandoffLandingUpdate, HostEnvironment, PrConfig, ReviewGate, RunLifecycle,
    TaskAutomationUpdate, dispatch_error_to_orbit, execute_job_with_resume, observe_candidate,
};
use orbit_types::task::{Task, TaskHistoryEntry, TaskStatus};
use orbit_types::workflow::automation::DirectLandingRequest;
use orbit_types::workflow::handoff::{
    HandoffArtifactRef, HandoffDelivery, LANDING_WAITING_FOR_BASE_EVENT, LandingWaitGate,
    OwnerLandingRefusal,
};
use orbit_types::workflow::{
    CI_BASE_SUSPECT_RECLASSIFIED_EVENT, CI_FAILURE_RECLASSIFIED_EVENT, CI_FAILURE_RECORDED_EVENT,
    CiBaseSuspectReclassification, CiFailureClass, CiInfrastructureRetryPolicy, CiRerunAdmission,
    CiRerunPlan, DeliveryRefusal, HeldFailure, JobRunState, PR_BASE_UPDATE_RESERVED_EVENT,
    PrBaseUpdateAdmission, PrBaseUpdateReservation, UNMET_CRITERIA_REPORTED_EVENT,
    ci_failure_ledger, decide_ci_rerun_with_policy, decide_pr_base_update,
};
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tempfile::{TempDir, tempdir};

use crate::git_fixture::LocalIntegration;
use crate::held_fixture::{self, LastRead};
use crate::pr_landing::host;

macro_rules! scenario_family {
    ($(#[$attr:meta])* $name:ident: $($row:ident),+ $(,)?) => {
        $(#[$attr])*
        #[test]
        fn $name() {
            crate::git_fixture::isolated(module_path!(), stringify!($name), || {
                crate::git_fixture::run_scenarios(&[$((stringify!($row), $row as fn())),+]);
            });
        }
    };
}

const TASK_ID: &str = "T1";

const RUN_ID: &str = "jrun-landing-test";

const STOP: HandoffLandingStep = Stop { repairable: false };

const NO_RERUN_UPDATE_OR_MERGE: &[&str] = &["ci.rerun_failed", "pr.update_branch", "pr.merge"];

const NO_RERUN_OR_UPDATE: &[&str] = &["ci.rerun_failed", "pr.update_branch"];

const NO_MERGE_OR_UPDATE: &[&str] = &["pr.merge", "pr.update_branch"];

const CLIPPY_DEAD_CODE: &str = "Run cargo clippy --workspace -- -D warnings\n\
     error: function `stale_helper` is never used\n\
     --> crates/orbit-engine/src/lib.rs:10:4\n\
     ##[error]Process completed with exit code 101.";

const CANDIDATE_ERROR: &str = "Run cargo clippy --workspace -- -D warnings\n\
     error[E0425]: cannot find value `delivered` in this scope\n\
     ##[error]Process completed with exit code 101.";

const NETWORK_FLAKE: &str = "Run cargo fetch\n\
     error: failed to download from `https://index.crates.io/config.json`\n\
     curl: (28) Operation timed out after 30000 milliseconds\n\
     ##[error]Process completed with exit code 101.";

const UNTOUCHED_TEST_FAILURE: &str = "error: shutdown test timed out\n --> README.md:1:1\n";

const RETRY_UNREADABLE: &str =
    "workflow prerequisite evidence is unavailable (retry requires a completed failed attempt)";

type RecordError = (fn(&HandoffLandingStep) -> bool, OrbitError);

struct LandingHost {
    repo: PathBuf,
    context: HandoffLandingContext,
    steps: Mutex<Vec<HandoffLandingStep>>,
    intents: Mutex<Vec<(DirectLandingRequest, String)>>,
    /// Errors the owner's journal returns, in order, for the next recorded
    /// step each predicate matches; the step is not recorded.
    record_errors: Mutex<VecDeque<RecordError>>,
    /// Errors the owner returns, in order, for the next context reads.
    context_errors: Mutex<VecDeque<OrbitError>>,
    held: AtomicBool,
    unreadable: AtomicBool,
    /// Found by the reads that follow the next recorded landing intent.
    at_intent: Mutex<Option<LastRead>>,
}

impl LandingHost {
    fn last_step(&self) -> Option<HandoffLandingStep> {
        self.steps.lock().unwrap().last().cloned()
    }
}

impl_test_host! {
    impl HostEnvironment for LandingHost {
        fn git_integrator(
            &self,
            _action: orbit_types::workflow::EngineDeterministicAction,
            _run_id: Option<&str>,
        ) -> Result<Option<&dyn Integrator>, OrbitError> {
            Ok(Some(&LocalIntegration))
        }

    }
}

impl_test_host! {
    impl RuntimeHostRunSettings for LandingHost {
        fn run_settings(&self) -> std::sync::Arc<orbit_engine::RunSettings> {
            std::sync::Arc::new(orbit_engine::RunSettings {
                execution: orbit_engine::ExecutionSettings::resolve(&orbit_common::Env::capture()),
                repo_root: Some(self.repo.to_string_lossy().into_owned()),
                ..orbit_engine::RunSettings::default()
            })
        }
    }
}

impl_test_host! {
    impl RunLifecycle for LandingHost {
        fn get_task(&self, id: &str) -> Result<Task, OrbitError> {
            if self.unreadable.load(Ordering::SeqCst) {
                return Err(OrbitError::Store("task record is damaged".into()));
            }
            Ok(held_fixture::task(id, self.held.load(Ordering::SeqCst)))
        }

        fn get_task_history(&self, _: &str) -> Result<Vec<TaskHistoryEntry>, OrbitError> {
            Ok(Vec::new())
        }

        fn record_direct_landing_intent(
            &self,
            req: &DirectLandingRequest,
        ) -> Result<(), OrbitError> {
            let tip = git_rev(&self.repo, "main");
            self.intents.lock().unwrap().push((req.clone(), tip));
            match self.at_intent.lock().unwrap().take() {
                Some(LastRead::Held) => self.held.store(true, Ordering::SeqCst),
                Some(LastRead::Unreadable) => self.unreadable.store(true, Ordering::SeqCst),
                None => {}
            }
            Ok(())
        }

        fn withdraw_direct_landing_intent(
            &self,
            req: &DirectLandingRequest,
        ) -> Result<(), OrbitError> {
            self.intents.lock().unwrap().retain(|(kept, _)| kept != req);
            Ok(())
        }
    }
}

impl_test_host! {
    impl ReviewGate for LandingHost {
        fn handoff_landing_context(&self, _: &str) -> Result<HandoffLandingContext, OrbitError> {
            if let Some(error) = self.context_errors.lock().unwrap().pop_front() {
                return Err(error);
            }
            Ok(self.context.clone())
        }

        fn record_handoff_landing(&self, update: &HandoffLandingUpdate) -> Result<(), OrbitError> {
            let mut injected = self.record_errors.lock().unwrap();
            if injected.front().is_some_and(|(hit, _)| hit(&update.step)) {
                return Err(injected.pop_front().unwrap().1);
            }
            drop(injected);
            self.steps.lock().unwrap().push(update.step.clone());
            Ok(())
        }
    }
}

/// Rechecked stale NoDiff/already-landed evidence stops and holds in review [ORB-25394].
struct StaleEvidenceHost {
    context: HandoffLandingContext,
    steps: Mutex<Vec<HandoffLandingStep>>,
    stops: Mutex<Vec<String>>,
}

impl_test_host! { impl HostEnvironment for StaleEvidenceHost {} }

impl_test_host! { impl RuntimeHostRunSettings for StaleEvidenceHost {} }

impl_test_host! {
    impl RunLifecycle for StaleEvidenceHost {
        fn get_task(&self, _: &str) -> Result<Task, OrbitError> {
            Ok(unheld_task())
        }

        fn get_task_history(&self, _: &str) -> Result<Vec<TaskHistoryEntry>, OrbitError> {
            Ok(Vec::new())
        }
    }
}

impl_test_host! {
    impl ReviewGate for StaleEvidenceHost {
        fn handoff_landing_context(&self, _: &str) -> Result<HandoffLandingContext, OrbitError> {
            Ok(self.context.clone())
        }

        fn record_handoff_landing(&self, update: &HandoffLandingUpdate) -> Result<(), OrbitError> {
            if matches!(update.step, Complete) {
                return Err(OrbitError::DeliveryRefused { cause: None,
                    refusal: DeliveryRefusal::EvidenceStale,
                    message: "already_landed_unverified: task scope changed at scope.relations; \
                              revalidate the current requirements, selectors and comments"
                    .into(),
            });
        }
        if matches!(update.step, Stop { .. }) {
            self.stops.lock().unwrap().push(update.evidence.clone());
        }
        self.steps.lock().unwrap().push(update.step.clone());
        Ok(())
    }
    }
}

/// Journal guards: Stop needs a resolved intent; settled attempts reject further writes.
struct ReconciliationHost {
    context: Mutex<HandoffLandingContext>,
    updates: Mutex<Vec<HandoffLandingUpdate>>,
    status: Value,
}

impl_test_host! {
    impl HostEnvironment for ReconciliationHost {
        fn run_private_vcs_operation(&self, op: &str, _: Value) -> Result<Value, OrbitError> {
            assert_eq!(
                op, "pr.status",
                "reconciliation must not send another merge"
            );
            Ok(json!({"pull_request": self.status}))
        }
    }
}

impl_test_host! { impl RuntimeHostRunSettings for ReconciliationHost {} }

impl_test_host! {
    impl RunLifecycle for ReconciliationHost {
        fn get_task(&self, _: &str) -> Result<Task, OrbitError> {
            Ok(unheld_task())
        }

        fn get_task_history(&self, _: &str) -> Result<Vec<TaskHistoryEntry>, OrbitError> {
            Ok(Vec::new())
        }
    }
}

impl_test_host! {
    impl ReviewGate for ReconciliationHost {
        fn handoff_landing_context(&self, _: &str) -> Result<HandoffLandingContext, OrbitError> {
            Ok(self.context.lock().unwrap().clone())
        }

        fn record_handoff_landing(&self, update: &HandoffLandingUpdate) -> Result<(), OrbitError> {
            let mut updates = self.updates.lock().unwrap();
            if updates
                .last()
                .is_some_and(|u| matches!(u.step, Stop { .. }))
            {
                return Err(OrbitError::InvalidInput(
                    "landing attempt is already settled".into(),
                ));
            }
            let mut ctx = self.context.lock().unwrap();
            match &update.step {
                ResolveIntent { intent_id, .. } => {
                    assert_eq!(ctx.unresolved_merge_intent.as_ref(), Some(intent_id));
                    ctx.unresolved_merge_intent = None;
                }
                Stop { .. } => assert!(
                    ctx.unresolved_merge_intent.is_none(),
                    "Stop follows resolution"
                ),
                other => panic!("a mismatched reconciled PR must not reach {other:?}"),
            }
            updates.push(update.clone());
            Ok(())
        }
    }
}

/// An open PR fixture with fixed merge state and rollup; records any non-read op.
struct OpenPullRequestHost {
    _sandbox: TempDir,
    context: HandoffLandingContext,
    steps: Mutex<Vec<HandoffLandingStep>>,
    merge_state: &'static str,
    rollup: Value,
    review_decision: &'static str,
    /// The head's failed-run history in the head-bound read. `None` omits
    /// it, so no skipped or neutral check can be shown never to have failed.
    check_suites: Option<Value>,
    sent: Mutex<Vec<String>>,
}

impl OpenPullRequestHost {
    fn steps(&self) -> Vec<HandoffLandingStep> {
        self.steps.lock().unwrap().clone()
    }

    fn sent_ops(&self) -> Vec<String> {
        self.sent.lock().unwrap().clone()
    }

    fn new(merge_state: &'static str, rollup: Value) -> Self {
        let sandbox = tempdir().unwrap();
        let context = pr_context(sandbox.path());
        Self {
            _sandbox: sandbox,
            context,
            steps: Mutex::default(),
            merge_state,
            rollup,
            review_decision: "",
            check_suites: None,
            sent: Mutex::default(),
        }
    }
}

impl_test_host! {
    impl HostEnvironment for OpenPullRequestHost {
        fn run_private_vcs_operation(&self, op: &str, input: Value) -> Result<Value, OrbitError> {
            let c = &self.context.candidate;
            let head = &c.candidate.commit;
            match op {
                "ci.commit_jobs" => Ok(json!({"jobs": []})),
                "pr.required_checks" if input["policy_rest_only"] == true => Ok(no_branch_policy()),
                "pr.required_checks" => {
                    let mut commit = json!({"oid": head, "statusCheckRollup": null});
                    if let Some(suites) = &self.check_suites {
                        commit["checkSuites"] = suites.clone();
                    }
                    Ok(report_base(
                        mirror_rollup(
                            json!({"pull_request": {
                                "headRefOid": head,
                                "commits": {"nodes": [{"commit": commit}]},
                            }}),
                            &self.rollup,
                        ),
                        &c.base_branch,
                        None,
                    ))
                }
                "pr.status" => Ok(
                    json!({
                        "pull_request": {
                            "state": "OPEN",
                            "headRefName": c.source_branch,
                            "baseRefName": c.base_branch,
                            "headRefOid": head,
                            "mergeStateStatus": self.merge_state,
                            "reviewDecision": self.review_decision,
                            "statusCheckRollup": self.rollup,
                        },
                    }),
                ),
                _ => {
                    self.sent.lock().unwrap().push(op.to_string());
                    Err(OrbitError::Execution(format!("fixture sends no {op}")))
                }
            }
        }
    }
}

impl_test_host! { impl RuntimeHostRunSettings for OpenPullRequestHost {} }

impl_test_host! { impl Dispatch for OpenPullRequestHost {} }

impl_test_host! { impl Recovery for OpenPullRequestHost {} }

impl_test_host! {
    impl RunLifecycle for OpenPullRequestHost {
        fn get_task(&self, _: &str) -> Result<Task, OrbitError> {
            Ok(unheld_task())
        }

        fn get_task_history(&self, _: &str) -> Result<Vec<TaskHistoryEntry>, OrbitError> {
            Ok(Vec::new())
        }
    }
}

impl_test_host! {
    impl ReviewGate for OpenPullRequestHost {
        fn handoff_landing_context(&self, _: &str) -> Result<HandoffLandingContext, OrbitError> {
            Ok(self.context.clone())
        }

        fn record_handoff_landing(&self, update: &HandoffLandingUpdate) -> Result<(), OrbitError> {
            self.steps.lock().unwrap().push(update.step.clone());
            Ok(())
        }
    }
}

struct FakeJob {
    run_id: u64,
    job_id: u64,
    conclusion: &'static str,
    log: FakeLog,
    run_attempt: u64,
    event: &'static str,
}

#[derive(Clone, Copy)]
enum FakeLog {
    Text(&'static str),
    Unrecovered,
    Unreadable,
}

#[derive(Clone, Copy, Default, Debug)]
enum UpdateShape {
    #[default]
    CleanMerge,
    Foreign,
    Dirty,
    NotAMerge,
    BaseGone,
}

#[derive(Default)]
struct ForgeState {
    head: String,
    held: bool,
    task_unreadable: bool,
    /// Found by the reads that follow the next recorded merge intent.
    at_intent: Option<LastRead>,
    merged: bool,
    merge_in_progress: Option<bool>,
    /// When set, the Nth `pr.status` after the in-progress merge response
    /// reports this pull request merged. `None` applies `merge_in_progress`
    /// immediately, before that read.
    in_progress_merged_on_read: Option<u32>,
    in_progress_status_reads: u32,
    saw_in_progress_merge: bool,
    /// When set, the in-progress merge answer moves the landing clock to this
    /// value, so tests can model the response consuming the landing budget.
    in_progress_clock: Option<(Arc<AtomicU64>, u64)>,
    /// Reading the task history moves the landing clock to this value, so
    /// tests can model an attempt spent by the time it reads a reservation.
    history_clock: Option<(Arc<AtomicU64>, u64)>,
    merge_commit: Option<String>,
    jobs: HashMap<String, FakeJob>,
    job_times: HashMap<u64, (String, String)>,
    base_push_provider: bool,
    real_rerun_plan: bool,
    unreadable: Vec<String>,
    log_timeouts: HashMap<u64, u64>,
    after_rerun: Option<FakeJob>,
    rerun_replies: VecDeque<Result<(), String>>,
    fail_second_rerun_history: bool,
    rerun_plan_error: Option<&'static str>,
    queued_rerun: bool,
    after_update: Option<FakeJob>,
    update: UpdateShape,
    merge_states: VecDeque<&'static str>,
    review_decision: Option<&'static str>,
    /// [ORB-16185] Failed required `CodeQL` aggregate whose annotation names this file.
    aggregate: Option<&'static str>,
    after_recovery_aggregate: Option<&'static str>,
    extra_unanswered_check: bool,
    observations: VecDeque<Value>,
    policies: VecDeque<Value>,
    rest_policy: Option<Value>,
    gates: VecDeque<Value>,
    /// Scripted transient `pr.required_checks` read failures remaining [ORB-29163].
    required_check_transients: u32,
    /// The 1-based GraphQL `pr.required_checks` read that answers as a
    /// completion-budget expiry, as the production deadline produces it.
    budget_expired_graphql_read: Option<u32>,
    /// The 1-based policy-only `pr.required_checks` read answering likewise.
    budget_expired_policy_read: Option<u32>,
    required_graphql_reads: u32,
    required_policy_reads: u32,
    /// Scripted transient `pr.merge_capabilities` read failures remaining.
    merge_capabilities_transients: u32,
    bubblewrap: VecDeque<Result<Option<orbit_types::workflow::ObservedEvidence>, String>>,
    bubblewrap_calls: Vec<(u64, String)>,
    merge_errors: VecDeque<(bool, String)>,
    merge_not_sent: bool,
    /// How the base moves while merge capabilities resolve, after the
    /// verdict: `retarget` to another branch or `advance` its tip.
    base_move: Option<&'static str>,
    /// The move `base_move` made, which later head-bound reads report.
    base_moved: Option<&'static str>,
    /// The rollup the last mergeable `pr.status` answer reported, which the
    /// head-bound `pr.required_checks` read of the same head also reports.
    last_rollup: Value,
}

type LiveCompletionHoldRules =
    Option<Result<Vec<orbit_types::workflow::CompletionHoldRule>, String>>;

/// PR #42 fake forge with one `CI / clippy` check per commit and real Git updates.
struct FakeForge {
    repo: PathBuf,
    remote: Option<PathBuf>,
    context: HandoffLandingContext,
    state: Mutex<ForgeState>,
    ops: Mutex<Vec<(String, Value)>>,
    updates: Mutex<Vec<HandoffLandingUpdate>>,
    history: Mutex<Vec<TaskHistoryEntry>>,
    fail_stop: Mutex<bool>,
    rules: Vec<orbit_types::workflow::CompletionHoldRule>,
    live_rules: Arc<Mutex<LiveCompletionHoldRules>>,
    extra_tag: Arc<AtomicUsize>,
    ci_retry_policy: CiInfrastructureRetryPolicy,
}

impl FakeForge {
    fn new(sandbox: &Path, owed: bool) -> Self {
        let mut ctx = pr_context(sandbox);
        if owed {
            ctx.owed_hosted_checks = vec!["CI / clippy".into()];
        }
        let head = ctx.candidate.candidate.commit.clone();
        Self {
            repo: ctx.workspace_path.clone(),
            remote: None,
            context: ctx,
            state: Mutex::new(ForgeState {
                head,
                ..ForgeState::default()
            }),
            ops: Mutex::default(),
            updates: Mutex::default(),
            history: Mutex::default(),
            fail_stop: Mutex::default(),
            rules: vec![],
            live_rules: Arc::default(),
            extra_tag: Arc::default(),
            ci_retry_policy: Default::default(),
        }
    }

    fn with_state<R>(&self, f: impl FnOnce(&mut ForgeState) -> R) -> R {
        f(&mut self.state.lock().unwrap())
    }

    fn set_after_rerun(&self, job: FakeJob) {
        self.with_state(|s| s.after_rerun = Some(job));
    }

    fn set_after_update(&self, job: FakeJob) {
        self.with_state(|s| s.after_update = Some(job));
    }

    fn publish(&mut self, remote: &Path) {
        let (repo, origin) = (
            self.repo.to_string_lossy().into_owned(),
            remote.to_string_lossy(),
        );
        git(remote, &["clone", "-q", "--bare", &repo, "."]);
        git(&self.repo, &["remote", "add", "origin", &origin]);
        git(&self.repo, &["fetch", "-q", "origin"]);
        self.remote = Some(remote.to_path_buf());
    }

    fn job(&self, commit: &str, job: FakeJob) {
        self.with_state(|s| {
            s.jobs.insert(commit.to_string(), job);
        });
    }

    fn sent(&self, op: &str) -> Vec<Value> {
        self.ops
            .lock()
            .unwrap()
            .iter()
            .filter(|(s, _)| s == op)
            .map(|(_, v)| v.clone())
            .collect()
    }

    fn steps(&self) -> Vec<HandoffLandingStep> {
        self.updates
            .lock()
            .unwrap()
            .iter()
            .map(|u| u.step.clone())
            .collect()
    }

    fn last_evidence(&self) -> String {
        self.updates
            .lock()
            .unwrap()
            .last()
            .unwrap()
            .evidence
            .clone()
    }

    fn stop_reason(&self) -> String {
        evidence_of(self)["reason"]["value"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    fn history_count(&self, event: &str) -> usize {
        self.history
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.event == event)
            .count()
    }

    fn history_notes(&self, event: &str) -> Vec<Value> {
        let hist = self.history.lock().unwrap();
        hist.iter()
            .filter(|r| r.event == event)
            .map(|r| serde_json::from_str(r.note.as_deref().unwrap()).unwrap())
            .collect()
    }

    fn push_history(&self, row: TaskHistoryEntry) {
        self.history.lock().unwrap().push(row);
    }

    fn assert_sent(&self, op: &str, expected: usize, label: &str) {
        assert_eq!(self.sent(op).len(), expected, "{label}: {op}");
    }

    fn assert_none(&self, ops: &[&str], label: &str) {
        assert_not_sent(self, ops, label);
    }

    fn assert_step(&self, step: HandoffLandingStep, label: &str) {
        assert_steps(&self.steps(), &[step], label);
    }

    fn assert_reason(&self, label: &str, parts: &[&str]) {
        assert_contains(&self.stop_reason(), parts, label);
    }
}

impl_test_host! {
    impl HostEnvironment for FakeForge {
        fn current_completion_hold_rules(
            &self,
        ) -> Result<Vec<orbit_types::workflow::CompletionHoldRule>, OrbitError> {
            match self.live_rules.lock().unwrap().as_ref() {
                Some(Ok(rules)) => Ok(rules.clone()),
                Some(Err(message)) => Err(OrbitError::Io(message.clone())),
                None => Ok(self.rules.clone()),
            }
        }

        fn hosted_bubblewrap_tests(
            &self,
            _: &Path,
            number: u64,
            head: &str,
            _final_pass: bool,
        ) -> Result<Option<orbit_types::workflow::ObservedEvidence>, OrbitError> {
            let mut s = self.state.lock().unwrap();
            s.bubblewrap_calls.push((number, head.to_string()));
            match s.bubblewrap.pop_front() {
                Some(Ok(coverage)) => Ok(coverage),
                Some(Err(message)) => Err(OrbitError::Execution(message)),
                None => Ok(None),
            }
        }

        fn run_private_vcs_operation(&self, op: &str, input: Value) -> Result<Value, OrbitError> {
            self.ops
                .lock()
                .unwrap()
                .push((op.to_string(), input.clone()));
            let mut s = self.state.lock().unwrap();
            let c = &self.context.candidate;
            let job_st = |commit: &str, queued: bool, jobs: &HashMap<String, FakeJob>| {
                match jobs.get(commit).map(|j| j.conclusion) {
                    None if queued => ("COMPLETED", "FAILURE"),
                    None => ("IN_PROGRESS", ""),
                    Some("success") => ("COMPLETED", "SUCCESS"),
                    Some(_) => ("COMPLETED", "FAILURE"),
                }
            };
            match op {
                "ci.rerun_plan" => {
                    if s.real_rerun_plan {
                        drop(s);
                        return orbit_engine::run_private_vcs_operation(
                            &Env::capture(),
                            op,
                            &input,
                        );
                    }
                    if let Some(err) = s.rerun_plan_error {
                        return Err(OrbitError::Execution(err.into()));
                    }
                    let job = s.jobs.get(&s.head).unwrap();
                    if job.event != "pull_request" {
                        return Err(OrbitError::Execution("foreign retry event".into()));
                    }
                    let failed_job = json!({
                        "id": job.job_id,
                        "name": "clippy",
                        "started_at": "2026-10-26T14:00:00Z",
                        "completed_at": "2026-10-26T14:01:00Z",
                    });
                    Ok(json!({"plan": CiRerunPlan {
                        schema_version: 1, repository: c.repository.clone(), repository_id: 1,
                        pr_number: "42".into(), head_sha: s.head.clone(),
                        head_branch: c.source_branch.clone(), base_branch: c.base_branch.clone(),
                        accepted_base: c.base.commit.clone(), run_id: job.run_id,
                        run_attempt: job.run_attempt, workflow_id: 1,
                        roots: serde_json::from_value(input["roots"].clone()).unwrap(),
                        failed_jobs: vec![failed_job],
                        authentication: json!({}),
                    }}))
                }
                "ci.current_gates" => {
                    if !s.gates.is_empty() {
                        if s.gates.front() == Some(&json!("budget_expired")) {
                            pop_keep_last(&mut s.gates);
                            return Err(budget_expired());
                        }
                        return pop_or_auth(&mut s.gates);
                    }
                    Ok(json!({"gates_passed":true,"required":[],"missing":[]}))
                }
                "ci.emission_evidence" => Ok(json!({"evidence":null})),
                "pr.status" => {
                    if s.saw_in_progress_merge {
                        s.in_progress_status_reads = s.in_progress_status_reads.saturating_add(1);
                        if s.in_progress_merged_on_read == Some(s.in_progress_status_reads) {
                            s.merged = true;
                        }
                    }
                    let scripted =
                        (!s.merge_states.is_empty()).then(|| pop_keep_last(&mut s.merge_states));
                    let (status, conc) = job_st(&s.head, s.queued_rerun, &s.jobs);
                    let ms = scripted.unwrap_or(match conc {
                        _ if s.aggregate.is_some() => "BLOCKED",
                        "SUCCESS" => "CLEAN",
                        "" => "PENDING",
                        _ => "BLOCKED",
                    });
                    let mut rollup = vec![check_run("clippy", "CI", status, conc)];
                    if s.aggregate.is_some() {
                        rollup.push(check_run("CodeQL", "", "COMPLETED", "FAILURE"));
                    }
                    if s.extra_unanswered_check {
                        rollup.push(check_run("optional", "Extra", "COMPLETED", "FAILURE"));
                    }
                    let merge_commit = s.merged.then(|| {
                        json!({"oid": s.merge_commit.as_deref().unwrap_or("provider-merge")})
                    });
                    let mut pr = json!({
                        "number": 42,
                        "url": "https://github.com/owner/repository/pull/42",
                        "state": pick(s.merged, "MERGED", "OPEN"),
                        "headRefName": c.source_branch,
                        "baseRefName": c.base_branch,
                        "headRefOid": s.head,
                        "mergeStateStatus": ms,
                        "reviewDecision": s.review_decision.unwrap_or(""),
                        "mergeCommit": merge_commit,
                        "statusCheckRollup": rollup,
                    });
                    if !s.merged && !s.observations.is_empty() {
                        let patch = s.observations.front().unwrap().as_object().unwrap().clone();
                        if let Some(err) = patch.get("error").and_then(Value::as_str) {
                            return Err(OrbitError::Execution(err.into()));
                        }
                        pr.as_object_mut().unwrap().extend(patch);
                        if s.observations.len() > 1 {
                            s.observations.pop_front();
                        }
                    }
                    // Only a mergeable head reaches the gate that judges every check.
                    s.last_rollup = match pr["mergeStateStatus"].as_str() {
                        Some("CLEAN" | "HAS_HOOKS" | "UNSTABLE") => pr["statusCheckRollup"].clone(),
                        _ => Value::Null,
                    };
                    Ok(json!({"pull_request": pr}))
                }
                "pr.required_checks" if input["policy_rest_only"] == true => {
                    s.required_policy_reads += 1;
                    if s.budget_expired_policy_read == Some(s.required_policy_reads) {
                        return Err(budget_expired());
                    }
                    Ok(s.rest_policy.clone().unwrap_or_else(no_branch_policy))
                }
                "pr.required_checks" => {
                    s.required_graphql_reads += 1;
                    if s.budget_expired_graphql_read == Some(s.required_graphql_reads) {
                        return Err(budget_expired());
                    }
                    if s.required_check_transients > 0 {
                        s.required_check_transients -= 1;
                        return Err(transient_vcs_err("pr.required_checks"));
                    }
                    if !s.policies.is_empty() {
                        let moved = s.base_moved;
                        return pop_or_auth(&mut s.policies).map(|p| {
                            report_base(mirror_rollup(p, &s.last_rollup), &c.base_branch, moved)
                        });
                    }
                    let rc = s.last_rollup.as_array().and_then(|xs| {
                        xs.iter()
                            .find(|i| i.get("name").and_then(Value::as_str) == Some("clippy"))
                    });
                    let (st, conc) = rc.map_or_else(
                        || job_st(&s.head, s.queued_rerun, &s.jobs),
                        |e| {
                            (
                                e.get("status")
                                    .and_then(Value::as_str)
                                    .unwrap_or("COMPLETED"),
                                e.get("conclusion")
                                    .and_then(Value::as_str)
                                    .unwrap_or_default(),
                            )
                        },
                    );
                    let mut policy = pending_policy(&s.head, st, true);
                    policy_first(&mut policy)["conclusion"] = json!(conc);
                    let nodes = policy_nodes(&mut policy).as_array_mut().unwrap();
                    if s.aggregate.is_some() {
                        nodes.push(json!({
                            "__typename": "CheckRun",
                            "name": "CodeQL",
                            "status": "COMPLETED",
                            "conclusion": "FAILURE",
                            "isRequired": true,
                            "databaseId": 7001,
                            "checkSuite": {"app": {"databaseId": 57789}, "workflowRun": null},
                        }));
                    }
                    if s.extra_unanswered_check {
                        let node =
                            check_node_wf("optional", "Extra", "COMPLETED", "FAILURE", false);
                        nodes.push(node);
                    }
                    Ok(report_base(
                        mirror_rollup(policy, &s.last_rollup),
                        &c.base_branch,
                        s.base_moved,
                    ))
                }
                "ci.check_annotations" => {
                    let path = s.aggregate.expect("an aggregate was scripted");
                    let got = (&input["check_run_id"], &input["app_id"], &input["head_sha"]);
                    assert_eq!(got, (&json!(7001), &json!(57789), &json!(s.head)));
                    let blob = format!(
                        "https://github.com/owner/repository/blob/{}/{path}",
                        s.head
                    );
                    let ann = json!({
                        "path": path,
                        "start_line": 1,
                        "end_line": 1,
                        "blob_href": blob,
                        "annotation_level": "failure",
                        "title": "Uncontrolled data used in path expression",
                        "message": "This path depends on a user-provided value.",
                    });
                    Ok(json!({
                        "repository": "owner/repository",
                        "pr": 42,
                        "head_sha": s.head,
                        "check_run": {
                            "id": 7001, "name": "CodeQL", "app_id": 57789,
                            "conclusion": "failure", "annotations_count": 1,
                        },
                        "annotations": [ann],
                    }))
                }
                "ci.commit_check_runs" => {
                    let commit = input["commit"].as_str().unwrap();
                    let (st, conc) = match s.jobs.get(commit).map(|j| j.conclusion) {
                        None if s.queued_rerun => ("completed", Some("failure")),
                        None => ("in_progress", None),
                        Some(c) => ("completed", Some(c)),
                    };
                    let mut runs = vec![json!({
                        "id": 1, "name": "clippy", "status": st,
                        "conclusion": conc, "head_sha": commit,
                    })];
                    if s.aggregate.is_some() {
                        runs.push(json!({
                            "id": 2, "name": "CodeQL", "status": "completed",
                            "conclusion": "failure", "head_sha": commit,
                        }));
                    }
                    Ok(json!({"commit": commit, "total_count": runs.len(), "check_runs": runs}))
                }
                "ci.commit_jobs" => {
                    if s.base_push_provider && input["base_push_tip"].is_string() {
                        return orbit_engine::run_private_vcs_operation(
                            &Env::capture(),
                            op,
                            &input,
                        );
                    }
                    let commit = input["commit"].as_str().unwrap();
                    if s.unreadable.iter().any(|bad| bad == commit) {
                        let msg = "gh api failed: HTTP 401: Bad credentials";
                        return Err(OrbitError::Execution(msg.into()));
                    }
                    let jobs: Vec<Value> = s
                        .jobs
                        .iter()
                        .filter(|(sha, _)| match input["base_push_tip"].as_str() {
                            Some(tip) => {
                                git(&self.repo, &["merge-base", commit, sha]) == commit
                                    && git(&self.repo, &["merge-base", sha, tip]) == **sha
                            }
                            None => *sha == commit,
                        })
                        .map(|(sha, j)| {
                            let mut v = json!({
                                "run_id": j.run_id, "job_id": j.job_id,
                                "workflow": "CI", "workflow_id": 1,
                                "started_at": "2026-10-26T14:00:00Z",
                                "completed_at": "2026-10-26T14:01:00Z",
                                "name": "clippy", "status": "completed",
                                "conclusion": j.conclusion,
                                "failed_step": (j.conclusion == "failure").then_some("Run clippy"),
                                "run_attempt": j.run_attempt, "event": j.event,
                                "pull_requests": [{"number": 42}],
                                "pull_request_numbers": [42],
                                "head_sha": sha, "head_branch": c.source_branch,
                                "repository_id": 1, "repository": c.repository,
                            });
                            if let Some((start, end)) = s.job_times.get(&j.job_id) {
                                (
                                    v["started_at"],
                                    v["completed_at"],
                                    v["run_started_at"],
                                    v["run_status"],
                                ) = (json!(start), json!(end), json!(start), json!("completed"));
                            }
                            v
                        })
                        .collect();
                    Ok(json!({"commit": commit, "jobs": jobs}))
                }
                "ci.job_log" => {
                    let job_id: u64 = input["job_id"].as_str().unwrap().parse().unwrap();
                    if let Some(rem) = s.log_timeouts.get_mut(&job_id)
                        && *rem > 0
                    {
                        *rem -= 1;
                        let err = "process timed out after 15000ms: gh run view --log";
                        return Ok(json!({"log": "", "fallback_error": err}));
                    }
                    match s.jobs.values().find(|j| j.job_id == job_id).expect("log").log {
                        FakeLog::Text(log) => {
                            Ok(json!({"log": log, "truncated": false, "fallback_error": null}))
                        }
                        FakeLog::Unrecovered => {
                            let err = format!("job {job_id} (`clippy`) returned no log text");
                            Ok(json!({"log": "", "truncated": false, "fallback_error": err}))
                        }
                        FakeLog::Unreadable => Err(OrbitError::Execution(
                            "gh api job logs failed: HTTP 502".into(),
                        )),
                    }
                }
                "ci.rerun_failed" => {
                    if let Some(Err(message)) = s.rerun_replies.pop_front() {
                        return Err(OrbitError::Execution(message));
                    }
                    let head = s.head.clone();
                    if s.queued_rerun {
                        s.jobs.remove(&head);
                    } else {
                        let mut rerun = s.after_rerun.take().expect("a scripted rerun");
                        let orig = s.jobs.get(&head).unwrap();
                        (rerun.run_attempt, rerun.event) = (orig.run_attempt + 1, orig.event);
                        s.job_times.insert(rerun.job_id, (at("14:02"), at("14:03")));
                        s.jobs.insert(head, rerun);
                    }
                    s.aggregate = s.after_recovery_aggregate.take();
                    Ok(json!({}))
                }
                "pr.update_branch" => {
                    assert_eq!(input["expected_head_sha"], s.head.as_str());
                    let merge = match &self.remote {
                        Some(remote) => provider_update(remote, &s.head, s.update),
                        None => {
                            let t =
                                git(&self.repo, &["merge-tree", "--write-tree", &s.head, "main"]);
                            let msg = "Merge branch 'main' into orbit/T1";
                            commit_tree(&self.repo, &t, &[&s.head, "main"], msg)
                        }
                    };
                    let after = s.after_update.take().expect("a scripted update");
                    s.jobs.insert(merge.clone(), after);
                    s.head = merge;
                    s.aggregate = s.after_recovery_aggregate.take();
                    Ok(json!({}))
                }
                "pr.merge_capabilities" => {
                    if let Some(moved) = s.base_move.take() {
                        s.base_moved = Some(moved);
                    }
                    if s.merge_capabilities_transients > 0 {
                        s.merge_capabilities_transients -= 1;
                        return Err(transient_vcs_err("pr.merge_capabilities"));
                    }
                    Ok(json!({"repository": {
                        "name_with_owner": c.repository, "base_branch": c.base_branch,
                        "allow_squash_merge": true, "allow_rebase_merge": false,
                        "allow_merge_commit": false, "allow_auto_merge": false,
                        "requires_linear_history": false,
                    }}))
                }
                "pr.merge" => {
                    assert_eq!(input["reviewed_head_sha"], s.head.as_str());
                    if std::mem::take(&mut s.merge_not_sent) {
                        assert_eq!(input["report_merge_not_sent"], true);
                        let diag = concat!(
                            "Put \"https://api.github.com/repos/a/b/pulls/42/merge\": ",
                            "net/http: TLS handshake timeout",
                        );
                        return Ok(json!({"merge_not_sent": diag}));
                    }
                    if let Some((merged, message)) = s.merge_errors.pop_front() {
                        if merged {
                            s.merged = true;
                        }
                        return Err(OrbitError::Execution(message));
                    }
                    if let Some(merged) = s.merge_in_progress {
                        s.saw_in_progress_merge = true;
                        if let Some((clock, now_ms)) = &s.in_progress_clock {
                            clock.store(*now_ms, Ordering::SeqCst);
                        }
                        if s.in_progress_merged_on_read.is_none() {
                            s.merged = merged;
                        }
                        return Ok(json!({
                            "merged": false,
                            "refusal": "merge_in_progress",
                            "stderr": "gh: Merge already in progress (HTTP 405)",
                        }));
                    }
                    s.merged = true;
                    Ok(json!({"landed_commit": "provider-merge"}))
                }
                other => panic!("the landing sent an unexpected {other}"),
            }
        }
    }
}

impl_test_host! {
    impl RuntimeHostRunSettings for FakeForge {
        fn run_settings(&self) -> std::sync::Arc<orbit_engine::RunSettings> {
            std::sync::Arc::new(orbit_engine::RunSettings {
                execution: orbit_engine::ExecutionSettings::resolve(&orbit_common::Env::capture()),
                completion_hold_rules: self.rules.clone(),
                pr_config: PrConfig {
                    ci_infrastructure_retry: self.ci_retry_policy,
                    ..Default::default()
                },
                ..orbit_engine::RunSettings::default()
            })
        }
    }
}

impl_test_host! {
    impl RunLifecycle for FakeForge {
        fn get_task(&self, id: &str) -> Result<Task, OrbitError> {
            let state = self.state.lock().unwrap();
            if state.task_unreadable {
                return Err(OrbitError::Store("task record is damaged".into()));
            }
            let mut task = held_fixture::task(id, state.held);
            if !self.rules.is_empty() {
                task.complexity = Some(orbit_types::task::TaskComplexity::Hard);
                task.tags.push("security".into());
                if self.extra_tag.load(Ordering::SeqCst) > 0 {
                    task.tags.push("late".into());
                }
            }
            Ok(task)
        }

        fn apply_task_automation_update(
            &self,
            _: &str,
            _: TaskAutomationUpdate,
        ) -> Result<(), OrbitError> {
            let msg = "active execution claim requires a claim-scoped mutation";
            Err(OrbitError::InvalidInput(msg.into()))
        }

        fn get_task_history(&self, _: &str) -> Result<Vec<TaskHistoryEntry>, OrbitError> {
            if let Some((clock, now_ms)) = &self.state.lock().unwrap().history_clock {
                clock.store(*now_ms, Ordering::SeqCst);
            }
            Ok(self.history.lock().unwrap().clone())
        }
    }
}

impl_test_host! {
    impl ReviewGate for FakeForge {
        fn admit_ci_rerun(
            &self,
            _: &[String],
            _: Option<&str>,
            plan: &CiRerunPlan,
            now_ms: u64,
        ) -> Result<CiRerunAdmission, OrbitError> {
            let mut h = self.history.lock().unwrap();
            let d = decide_ci_rerun_with_policy(&h, plan, self.ci_retry_policy, now_ms);
            if matches!(d, CiRerunAdmission::Reserved) {
                let ts = chrono::DateTime::from_timestamp_millis(now_ms as i64).unwrap();
                h.push(plan.reservation_entry(ts));
            }
            Ok(d)
        }

        fn claim_ci_rerun_second_send(
            &self,
            _: &[String],
            _: Option<&str>,
            plan: &CiRerunPlan,
            now_ms: u64,
        ) -> Result<bool, OrbitError> {
            let mut history = self.history.lock().unwrap();
            if !orbit_types::workflow::ci_rerun_second_send_available(&history, plan) {
                return Ok(false);
            }
            let at = chrono::DateTime::from_timestamp_millis(now_ms as i64).unwrap();
            let note = orbit_types::workflow::ci_rerun_second_send_note(plan).unwrap();
            history.push(
                TaskHistoryEntry::new(
                    at, "owner", orbit_types::workflow::CI_CHECK_RERUN_SECOND_SEND_EVENT,
                ).with_note(Some(note)),
            );
            Ok(true)
        }

        fn admit_handoff_base_update(
            &self,
            _: &str,
            req: &PrBaseUpdateReservation,
        ) -> Result<PrBaseUpdateAdmission, OrbitError> {
            ReviewGate::admit_pr_base_update(self, &[TASK_ID.into()], req)
        }

        fn admit_pr_base_update(
            &self,
            _: &[String],
            req: &PrBaseUpdateReservation,
        ) -> Result<PrBaseUpdateAdmission, OrbitError> {
            let mut h = self.history.lock().unwrap();
            let d = decide_pr_base_update(&h, req);
            if matches!(d, PrBaseUpdateAdmission::Reserved) {
                let note = Some(serde_json::to_string(req).unwrap());
                h.push(history_row("owner", PR_BASE_UPDATE_RESERVED_EVENT, note));
            }
            Ok(d)
        }

        fn handoff_landing_context(&self, _: &str) -> Result<HandoffLandingContext, OrbitError> {
            Ok(self.context.clone())
        }

        fn record_handoff_landing(&self, update: &HandoffLandingUpdate) -> Result<(), OrbitError> {
            if is_stop(&update.step) && std::mem::take(&mut *self.fail_stop.lock().unwrap()) {
                return Err(task_boundary_busy());
            }
            let record_intent = |intent_id: &str, resolved: bool| {
                let note = serde_json::to_string(&(intent_id, resolved, &update.evidence))
                    .expect("serialize claim_merge_intent note");
                self.push_history(history_row("owner-landing", "claim_merge_intent", Some(note)));
            };
            match &update.step {
                PublishIntent { intent_id } => {
                    record_intent(intent_id, false);
                    let mut state = self.state.lock().unwrap();
                    match state.at_intent.take() {
                        Some(LastRead::Held) => state.held = true,
                        Some(LastRead::Unreadable) => state.task_unreadable = true,
                        None => {}
                    }
                }
                ResolveIntent { intent_id, .. } => record_intent(intent_id, true),
                _ => {}
            }
            self.updates.lock().unwrap().push(update.clone());
            Ok(())
        }

        fn record_handoff_landing_completion_hold(
            &self,
            _: &str,
            entry: &TaskHistoryEntry,
            _: &str,
        ) -> Result<(), OrbitError> {
            self.push_history(entry.clone());
            Ok(())
        }

        fn record_handoff_landing_wait(&self, _: &str, reason: &str) -> Result<(), OrbitError> {
            let row = history_row("owner", LANDING_WAITING_FOR_BASE_EVENT, Some(reason.into()));
            self.push_history(row);
            Ok(())
        }

        fn record_handoff_landing_history(
            &self,
            id: &str,
            ev: &str,
            note: &str,
        ) -> Result<(), OrbitError> {
            let allowed = matches!(
                ev,
                "ci_check_rerun"
                    | "ci_check_rerun_send_failed"
                    | "ci_base_suspect"
                    | "ci_infrastructure_retry_backoff"
                    | "ci_infrastructure_retry_exhausted"
                    | CI_FAILURE_RECORDED_EVENT
                    | CI_FAILURE_RECLASSIFIED_EVENT
                    | CI_BASE_SUSPECT_RECLASSIFIED_EVENT
            );
            if id != self.context.handoff_id || !allowed {
                let msg = "current handoff claim does not authorize this history event";
                return Err(OrbitError::InvalidInput(msg.into()));
            }
            if ev == "ci_check_rerun_send_failed"
                && serde_json::from_str::<Value>(note).unwrap()["attempt"] == 2
                && std::mem::take(&mut self.state.lock().unwrap().fail_second_rerun_history)
            {
                return Err(OrbitError::Execution("simulated crash before history write".into()));
            }
            self.push_history(history_row("system", ev, Some(note.into())));
            Ok(())
        }
    }
}

/// The task a landing reads its holds from: under review, with none.
fn unheld_task() -> Task {
    host::task(TaskStatus::Review)
}

/// The branch policy answer for a base that neither rulesets nor classic
/// protection gate: both sources read, and GitHub answered protection 404.
fn no_branch_policy() -> Value {
    json!({"effective_rules": [], "classic_protection": {"absent": true}})
}

/// The typed error a deadline-bounded read answers when the landing budget
/// expires before or during it, as `Deadline::execute_accepting` produces.
fn budget_expired() -> OrbitError {
    OrbitError::DeliveryRefused {
        cause: None,
        refusal: DeliveryRefusal::CompletionBudgetExpired,
        message: "workflow prerequisite evidence is unavailable (completion deadline expired)"
            .into(),
    }
}

/// A head-bound read reports the pull request's base and its tip, as GitHub
/// does; `moved` is how the base changed after the verdict. A `baseRef` a
/// test set to null stays null: that answer is a deliberately unknown policy.
fn report_base(mut answer: Value, base: &str, moved: Option<&str>) -> Value {
    let Some(pr) = answer
        .get_mut("pull_request")
        .filter(|pr| pr.is_object() && !pr.get("baseRef").is_some_and(Value::is_null))
    else {
        return answer;
    };
    if moved == Some("retarget") {
        pr["baseRefName"] = json!("other-base");
    } else if pr.get("baseRefName").is_none() {
        pr["baseRefName"] = json!(base);
    }
    if !pr["baseRef"].is_object() {
        pr["baseRef"] = json!({});
    }
    if !pr["baseRef"]["target"].is_object() {
        pr["baseRef"]["target"] = json!({});
    }
    let target = &mut pr["baseRef"]["target"];
    if moved == Some("advance") {
        target["oid"] = json!("moved-tip");
    } else if target.get("oid").is_none() {
        target["oid"] = json!("base-tip");
    }
    answer
}

/// GitHub's status and head-bound reads of one head report the same checks:
/// add each check `rollup` reported that `policy` omits, as not required.
fn mirror_rollup(mut policy: Value, rollup: &Value) -> Value {
    if rollup.as_array().is_none_or(Vec::is_empty) {
        return policy;
    }
    let Some(commit) = policy.pointer_mut("/pull_request/commits/nodes/0/commit") else {
        return policy;
    };
    if commit["statusCheckRollup"].is_null() {
        commit["statusCheckRollup"] = json!({"contexts": {
            "pageInfo": {"hasNextPage": false},
            "nodes": [],
        }});
    }
    let Some(nodes) = commit
        .pointer_mut("/statusCheckRollup/contexts/nodes")
        .and_then(Value::as_array_mut)
    else {
        return policy;
    };
    let name = |check: &Value| {
        check
            .get("name")
            .or_else(|| check.get("context"))
            .cloned()
            .unwrap_or_default()
    };
    for check in rollup.as_array().into_iter().flatten() {
        if nodes.iter().any(|node| name(node) == name(check)) {
            continue;
        }
        let mut node = check.clone();
        node["isRequired"] = json!(false);
        if let Some(workflow) = node
            .as_object_mut()
            .and_then(|fields| fields.remove("workflowName"))
            .filter(|workflow| workflow.as_str().is_some_and(|name| !name.is_empty()))
        {
            // Keep any suite identity the check carries; add its workflow name.
            if !node["checkSuite"].is_object() {
                node["checkSuite"] = json!({});
            }
            if !node["checkSuite"]["workflowRun"].is_object() {
                node["checkSuite"]["workflowRun"] = json!({});
            }
            if !node["checkSuite"]["workflowRun"]["workflow"].is_object() {
                node["checkSuite"]["workflowRun"]["workflow"] = json!({});
            }
            node["checkSuite"]["workflowRun"]["workflow"]["name"] = workflow;
        }
        nodes.push(node);
    }
    policy
}

fn pick<T>(cond: bool, t: T, f: T) -> T {
    if cond { t } else { f }
}

fn pop_keep_last<T: Clone>(q: &mut VecDeque<T>) -> T {
    let val = q.front().unwrap().clone();
    if q.len() > 1 {
        q.pop_front();
    }
    val
}

fn pop_or_auth(q: &mut VecDeque<Value>) -> Result<Value, OrbitError> {
    let ans = pop_keep_last(q);
    if ans == json!("auth") {
        Err(OrbitError::Execution("HTTP 401: Bad credentials".into()))
    } else {
        Ok(ans)
    }
}

fn git_rev(repo: &Path, rev: &str) -> String {
    git(repo, &["rev-parse", rev])
}

fn commit_file(repo: &Path, path: &str, content: &str, msg: &str) -> String {
    let target = repo.join(path);
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(target, content).unwrap();
    git(repo, &["add", path]);
    git(repo, &["commit", "-q", "-m", msg]);
    git_rev(repo, "HEAD")
}

fn commit_tree(repo: &Path, tree: &str, parents: &[&str], msg: &str) -> String {
    let mut args = vec!["commit-tree", tree];
    for p in parents {
        args.extend(["-p", p]);
    }
    args.extend(["-m", msg]);
    git(repo, &args)
}

fn observe_local(
    repo: &Path,
    src: &str,
    base: &str,
) -> orbit_types::workflow::handoff::HandoffCandidate {
    observe_candidate(
        &Env::capture(),
        CandidateCheckout {
            workspace_path: repo,
            source: Some(src),
            base_branch: base,
            landing_branch: base,
            delivery: HandoffDelivery::LocalCandidate,
            fallback_repository: "workspace",
            base_sync: BaseSyncMode::Local,
        },
    )
    .unwrap()
}

fn owner_checkout(repo: &Path) -> LandingHost {
    git(repo, &["init", "-q", "-b", "main"]);
    fs::write(repo.join("README.md"), "base\n").unwrap();
    fs::create_dir_all(repo.join(".github/workflows")).unwrap();
    fs::write(repo.join(".github/workflows/ci.yml"), "name: CI\n").unwrap();
    git(repo, &["add", "README.md", ".github/workflows/ci.yml"]);
    git(repo, &["commit", "-q", "-m", "base"]);
    git(repo, &["checkout", "-q", "-b", "orbit/T1"]);
    commit_file(repo, "work.txt", "delivered\n", "candidate");
    git(repo, &["checkout", "-q", "main"]);
    LandingHost {
        repo: repo.to_path_buf(),
        context: HandoffLandingContext {
            security_state_review_required: false,
            handoff_id: "handoff-1".into(),
            task_id: TASK_ID.into(),
            claim_id: "claim-1".into(),
            producing_run_id: "run-1".into(),
            candidate: observe_local(repo, "orbit/T1", "main"),
            unresolved_merge_intent: None,
            workspace_path: repo.to_path_buf(),
            owed_hosted_checks: Vec::new(),
            automatic_repair_spent: false,
            automatic_retries_spent: false,
            operator_approved: false,
            approved_hold: None,
            owner_distributed_completion_done: false,
            earlier_recorded_pull_requests: Vec::new(),
        },
        steps: Mutex::default(),
        intents: Mutex::default(),
        record_errors: Mutex::default(),
        context_errors: Mutex::default(),
        held: AtomicBool::default(),
        unreadable: AtomicBool::default(),
        at_intent: Mutex::default(),
    }
}

fn owner_fixture() -> (TempDir, LandingHost) {
    let sandbox = tempdir().unwrap();
    let host = owner_checkout(sandbox.path());
    (sandbox, host)
}

fn land(host: &(impl RunLifecycle + ReviewGate + HostEnvironment)) -> Result<Value, OrbitError> {
    land_with(host, json!({}))
}

fn land_with(
    host: &(impl RunLifecycle + ReviewGate + HostEnvironment),
    extra: Value,
) -> Result<Value, OrbitError> {
    let mut input = json!({"handoff_id": "handoff-1", "task_id": TASK_ID, "run_id": RUN_ID});
    if let (Some(i), Value::Object(e)) = (input.as_object_mut(), extra) {
        i.extend(e);
    }
    handoff_land(host, &input)
}

fn land_now(
    host: &(impl RunLifecycle + ReviewGate + HostEnvironment),
) -> Result<Value, OrbitError> {
    land_with(host, json!({"max_wait_seconds": 0}))
}

fn land_cycles(
    host: &(impl RunLifecycle + ReviewGate + HostEnvironment),
    cycles: u64,
) -> Result<Value, OrbitError> {
    let input =
        json!({"max_wait_seconds": 30, "poll_interval_seconds": 5, "max_base_ci_cycles": cycles});
    with_vcs_retry_wait(|_| {}, || land_with(host, input))
}

fn counted_land(
    host: &(impl RunLifecycle + ReviewGate + HostEnvironment),
    input: Value,
) -> (Result<Value, OrbitError>, Vec<u64>) {
    let waits = Rc::new(RefCell::new(Vec::new()));
    let cap = waits.clone();
    let res = with_vcs_retry_wait(
        move |d| cap.borrow_mut().push(d.as_secs()),
        || land_with(host, input),
    );
    let durations = waits.borrow().clone();
    (res, durations)
}

fn land_poll(
    host: &(impl RunLifecycle + ReviewGate + HostEnvironment),
    max: u64,
    iv: u64,
) -> (Result<Value, OrbitError>, Vec<u64>) {
    counted_land(
        host,
        json!({"max_wait_seconds": max, "poll_interval_seconds": iv}),
    )
}

fn land_counting_polls(forge: &FakeForge) -> (Result<Value, OrbitError>, usize) {
    let polls = Arc::new(AtomicUsize::new(0));
    let c = polls.clone();
    let input = json!({"max_wait_seconds": 60, "poll_interval_seconds": 5});
    let res = with_vcs_retry_wait(
        move |_| {
            c.fetch_add(1, Ordering::SeqCst);
        },
        || land_with(forge, input),
    );
    (res, polls.load(Ordering::SeqCst))
}

fn pr_context(sandbox: &Path) -> HandoffLandingContext {
    let mut ctx = owner_checkout(sandbox).context;
    ctx.candidate.delivery = HandoffDelivery::PullRequest { number: 42 };
    ctx.candidate.repository = "owner/repository".into();
    ctx
}

fn fix_base(repo: &Path) -> String {
    commit_file(repo, "fix.txt", "the base's fix\n", "fix the base")
}

/// A fresh forge with candidate and base commits.
fn forge_fixture(owed: bool, spent: bool) -> (TempDir, FakeForge, String, String) {
    let sandbox = tempdir().unwrap();
    let mut forge = FakeForge::new(sandbox.path(), owed);
    forge.context.automatic_repair_spent = spent;
    let cand = forge.context.candidate.candidate.commit.clone();
    let base = forge.context.candidate.base.commit.clone();
    (sandbox, forge, cand, base)
}

fn published_forge(owed: bool, advance: bool) -> (TempDir, TempDir, FakeForge, String, String) {
    let remote = tempdir().unwrap();
    let (sandbox, mut forge, cand, base) = forge_fixture(owed, false);
    if advance {
        fix_base(&forge.repo);
    }
    forge.publish(remote.path());
    (remote, sandbox, forge, cand, base)
}

#[cfg(unix)]
fn install_fake_gh(repo: &Path, script: &str) -> impl Drop {
    use std::os::unix::fs::PermissionsExt;
    let bin = repo.join("bin");
    fs::create_dir(&bin).unwrap();
    let gh = bin.join("gh");
    fs::write(&gh, script).unwrap();
    fs::set_permissions(&gh, fs::Permissions::from_mode(0o755)).unwrap();
    let mut paths = vec![bin];
    paths.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap()));
    let path = std::env::join_paths(paths).unwrap();
    orbit_common::test_env::scoped([("PATH", Some(path.to_str().unwrap()))])
}

fn change_candidate_workflow(forge: &mut FakeForge) -> String {
    let src = forge.context.candidate.source_branch.clone();
    let base = forge.context.candidate.base_branch.clone();
    git(&forge.repo, &["checkout", "-q", &src]);
    let wf = ".github/workflows/ci.yml";
    commit_file(&forge.repo, wf, "name: changed CI\n", "change workflow");
    git(&forge.repo, &["checkout", "-q", &base]);
    let mut cand = observe_local(&forge.repo, &src, &base);
    cand.delivery = HandoffDelivery::PullRequest { number: 42 };
    cand.repository = "owner/repository".into();
    let commit = cand.candidate.commit.clone();
    forge.context.candidate = cand;
    forge.with_state(|s| s.head = commit.clone());
    commit
}

fn inherited_jobs(forge: &FakeForge, cand: &str, base: &str, fixed: &str, tip: FakeJob) {
    forge.job(cand, failed(1, 11, CLIPPY_DEAD_CODE));
    forge.job(base, failed(2, 21, CLIPPY_DEAD_CODE));
    forge.job(fixed, tip);
}

fn at(hhmm: &str) -> String {
    format!("2026-10-26T{hhmm}:00Z")
}

fn set_times(forge: &FakeForge, times: &[(u64, &str, &str)]) {
    forge.with_state(|s| {
        for (job, start, end) in times {
            s.job_times.insert(*job, (at(start), at(end)));
        }
    });
}

fn history_row(by: &str, event: &str, note: Option<String>) -> TaskHistoryEntry {
    TaskHistoryEntry {
        actor: None,
        at: chrono::Utc::now(),
        by: by.into(),
        event: event.into(),
        note,
        from_status: None,
        to_status: None,
        operation_id: None,
        decision: None,
        surface: None,
        caller: None,
    }
}

fn check_run(name: &str, wf: &str, status: &str, conclusion: &str) -> Value {
    json!({"__typename":"CheckRun","name":name,"workflowName":wf,"status":status,"conclusion":conclusion})
}

fn assert_not_sent(forge: &FakeForge, ops: &[&str], label: &str) {
    for op in ops {
        assert!(forge.sent(op).is_empty(), "{label}: sent {op}");
    }
}

fn assert_steps(steps: &[HandoffLandingStep], expected: &[HandoffLandingStep], label: &str) {
    assert_eq!(steps, expected, "{label}");
}

fn assert_landed(outcome: Result<Value, OrbitError>, label: &str) {
    let val = outcome.expect(label);
    assert_eq!(val["phase"], "landed", "{label}: {val}");
}

fn is_base_pending(error: &OrbitError) -> bool {
    matches!(error, OrbitError::DeliveryRefused { refusal, .. } if refusal.error_code() == "delivery_base_checks_pending")
}

fn ledger_classes(forge: &FakeForge) -> Vec<CiFailureClass> {
    ci_failure_ledger(&forge.history.lock().unwrap())
        .into_iter()
        .map(|e| e.class)
        .collect()
}

fn assert_contains(text: &str, parts: &[&str], label: &str) {
    for part in parts {
        assert!(text.contains(part), "{label}: {text}");
    }
}

fn evidence_of(forge: &FakeForge) -> Value {
    serde_json::from_str(&forge.last_evidence()).unwrap()
}

fn head_of(forge: &FakeForge) -> String {
    forge.with_state(|s| s.head.clone())
}

fn policy_commit(p: &mut Value) -> &mut Value {
    &mut p["pull_request"]["commits"]["nodes"][0]["commit"]
}

fn policy_contexts(p: &mut Value) -> &mut Value {
    &mut policy_commit(p)["statusCheckRollup"]["contexts"]
}

fn policy_nodes(p: &mut Value) -> &mut Value {
    &mut policy_contexts(p)["nodes"]
}

fn policy_first(p: &mut Value) -> &mut Value {
    &mut policy_nodes(p)[0]
}

fn rm_key(v: &mut Value, k: &str) {
    v.as_object_mut().unwrap().remove(k);
}

fn transient_vcs_err(op: &str) -> OrbitError {
    OrbitError::PrivateVcs(Box::new(orbit_common::PrivateVcsFailure {
        operation: op.into(),
        class: orbit_common::PrivateVcsFailureClass::TransientObservation,
        message: "gh: Something went wrong while executing your query".into(),
        read_throttle: None,
    }))
}

fn passed_forge() -> (TempDir, FakeForge, String, String) {
    let (sb, forge, head, base) = forge_fixture(false, false);
    forge.job(&head, passed(1, 11));
    (sb, forge, head, base)
}

fn owner_base_fixture() -> (TempDir, LandingHost, String) {
    let (sb, host) = owner_fixture();
    let base = git_rev(&host.repo, "main");
    (sb, host, base)
}

fn obs(ms: &str, rollup: Value) -> Value {
    json!({"mergeStateStatus": ms, "statusCheckRollup": rollup})
}

fn check_node_wf(name: &str, wf: &str, st: &str, conc: &str, required: bool) -> Value {
    json!({"__typename":"CheckRun","name":name,"status":st,"conclusion":conc,"isRequired":required,
           "checkSuite":{"workflowRun":{"workflow":{"name":wf}}}})
}

fn policy_with_nodes(head: &str, nodes: Vec<Value>) -> Value {
    json!({"pull_request":{"headRefOid":head,"commits":{"nodes":[{"commit":{
        "oid":head,
        "statusCheckRollup":{"contexts":{"pageInfo":{"hasNextPage":false},"nodes":nodes}},
    }}]}}})
}

fn rest_classic_policy(checks: &[(&str, Option<u64>)]) -> Value {
    let checks: Vec<_> = checks
        .iter()
        .map(|(c, a)| json!({"context": c, "app_id": a}))
        .collect();
    json!({"effective_rules":[],"classic_protection":{"required_status_checks":{"checks":checks}}})
}

fn assert_delivery_refused<'a>(
    error: &'a OrbitError,
    expected: DeliveryRefusal,
    label: &str,
) -> &'a str {
    let OrbitError::DeliveryRefused {
        refusal, message, ..
    } = error
    else {
        panic!("{label}: expected DeliveryRefused({expected:?}), got {error:?}");
    };
    assert_eq!(*refusal, expected, "{label}: {message}");
    message
}

fn assert_refused_has(error: &OrbitError, expected: DeliveryRefusal, parts: &[&str], label: &str) {
    assert_contains(
        assert_delivery_refused(error, expected, label),
        parts,
        label,
    );
}

fn owner_refusal(forge: &FakeForge) -> OwnerLandingRefusal {
    serde_json::from_str(&forge.last_evidence()).unwrap()
}

fn assert_waiting_gate(
    forge: &FakeForge,
    gate: Option<LandingWaitGate>,
    label: &str,
) -> OwnerLandingRefusal {
    let refusal = owner_refusal(forge);
    assert_eq!(refusal.waiting_gate, gate, "{label}");
    refusal
}

fn land_with_clock<T>(clock: &Arc<AtomicU64>, step: bool, f: impl FnOnce() -> T) -> (T, Vec<u64>) {
    let (now, wc, waits) = (
        clock.clone(),
        clock.clone(),
        Rc::new(RefCell::new(Vec::new())),
    );
    let cap = waits.clone();
    let out = with_prerequisite_clock(
        move || now.load(Ordering::SeqCst),
        |_, _| {},
        || {
            with_vcs_retry_wait(
                move |d| {
                    cap.borrow_mut().push(d.as_secs());
                    if step {
                        wc.fetch_add(d.as_millis() as u64, Ordering::SeqCst);
                    }
                },
                f,
            )
        },
    );
    let recorded = waits.borrow().clone();
    (out, recorded)
}

fn complete_evidence(forge: &FakeForge) -> String {
    forge
        .updates
        .lock()
        .unwrap()
        .iter()
        .find(|u| u.step == Complete)
        .unwrap()
        .evidence
        .clone()
}

fn publish_intent_id(forge: &FakeForge) -> String {
    forge
        .updates
        .lock()
        .unwrap()
        .iter()
        .find_map(|u| match &u.step {
            PublishIntent { intent_id } => Some(intent_id.clone()),
            _ => None,
        })
        .expect("publish intent recorded before merge")
}

fn assert_bubblewrap_settled(forge: &FakeForge, case: &str) {
    let seen = orbit_types::workflow::ObservedEvidence::from_completion_evidence(
        &complete_evidence(forge),
    );
    let settlement =
        orbit_types::workflow::UnmetCriteriaReport::settle(&forge.history.lock().unwrap(), &seen);
    assert!(settlement.hold.is_none(), "{case}: {settlement:?}");
    let met = settlement.met.expect("criterion met by pipeline");
    assert!(
        met.criteria.len() == 1 && met.criteria[0].criterion == 1,
        "{case}: {met:?}"
    );
    assert_eq!(
        met.criteria[0].owed_to,
        orbit_types::workflow::PostHandoffEvidence::BubblewrapTests,
        "{case}"
    );
}

fn check_names(section: &Value) -> Vec<(String, String)> {
    section["items"]
        .as_array()
        .expect("check category items")
        .iter()
        .map(|i| {
            (
                i["name"]["value"].as_str().expect("check name").to_string(),
                i["state"].as_str().expect("check state").to_string(),
            )
        })
        .collect()
}

fn assert_check_categories(
    checks: &Value,
    req: &[(&str, &str)],
    owed: &[(&str, &str)],
    opt: &[(&str, &str)],
    label: &str,
) {
    let ck = |k: &str, rows: &[(&str, &str)]| {
        let exp: Vec<_> = rows
            .iter()
            .map(|(n, s)| ((*n).into(), (*s).into()))
            .collect();
        assert_eq!(check_names(&checks[k]), exp, "{label}: {checks}");
    };
    ck("required", req);
    ck("review_owed", owed);
    ck("optional", opt);
}

fn a_local_candidate_landing_names_its_task_before_the_branch_moves() {
    let (_sb, host) = owner_fixture();
    let base = git_rev(&host.repo, "main");
    let candidate = host.context.candidate.candidate.commit.clone();

    land(&host).expect("the candidate fast-forwards");

    assert_eq!(git_rev(&host.repo, "main"), candidate);
    let expected = DirectLandingRequest {
        run_id: RUN_ID.into(),
        branch: "main".into(),
        before_commit: base.clone(),
        after_commit: candidate,
        task_ids: vec![TASK_ID.into()],
        handoff_id: Some("handoff-1".into()),
    };
    assert_eq!(
        *host.intents.lock().unwrap(),
        vec![(expected, base)],
        "intent retained before main moved"
    );
    assert_eq!(host.last_step(), Some(Complete));
}

fn owner_local_landing_refuses_and_preserves_cache_shaped_work() {
    let (_sb, host) = owner_fixture();
    let base = git_rev(&host.repo, "main");
    fs::create_dir_all(host.repo.join("pkg/__pycache__")).unwrap();
    let files = [
        ("pkg/__pycache__/notes.txt", b"owner notes\r\n".as_slice()),
        (
            "pkg/__pycache__/mod.cpython-312.pyc",
            b"\0owner bytecode\xff",
        ),
        ("fixture.pyc", b"\0standalone bytecode\xff"),
    ];
    for (p, b) in files {
        fs::write(host.repo.join(p), b).unwrap();
    }
    let status_args = ["status", "--porcelain", "--untracked-files=all"];
    let status = git(&host.repo, &status_args);

    let result = land(&host);

    for (p, b) in files {
        let got = fs::read(host.repo.join(p)).unwrap_or_else(|e| panic!("read {p}: {e}"));
        assert_eq!(got, b, "{p}");
    }
    let msg = result
        .expect_err("cache-shaped files make the owner checkout dirty")
        .to_string();
    assert_contains(
        &msg,
        &["owner landing checkout", "must be clean before"],
        "refusal",
    );
    for (p, _) in files {
        assert!(msg.contains(p), "missing {p} in refusal: {msg}");
    }
    assert_eq!(git_rev(&host.repo, "main"), base);
    assert_eq!(git(&host.repo, &status_args), status);
    assert!(host.intents.lock().unwrap().is_empty());
}

fn task_boundary_busy() -> OrbitError {
    OrbitError::StorageLockBusy {
        layer: orbit_common::StorageLayer::Store,
        message: "timed out after 30000ms acquiring task commit boundary".into(),
    }
}

fn is_publish(step: &HandoffLandingStep) -> bool {
    matches!(step, PublishIntent { .. })
}

fn is_stop(step: &HandoffLandingStep) -> bool {
    matches!(step, Stop { .. })
}

fn is_resolve(step: &HandoffLandingStep) -> bool {
    matches!(step, ResolveIntent { .. })
}

fn a_task_boundary_timeout_before_any_write_holds_the_landing_and_retries_once() {
    let (_sb, host, base) = owner_base_fixture();
    host.record_errors
        .lock()
        .unwrap()
        .push_back((is_publish, task_boundary_busy()));
    let held = land(&host).expect_err("the busy boundary stops the first attempt");
    assert_refused_has(
        &held,
        DeliveryRefusal::ForgeObservationUnavailable,
        &["stays in review", "acquiring task commit boundary"],
        "busy boundary",
    );
    assert_eq!(
        *host.steps.lock().unwrap(),
        vec![STOP],
        "one stop, no intent"
    );
    assert_held_then_retry_lands_once(&host, &held, &base);
}

fn an_unrelated_record_error_still_fails_the_landing() {
    let (_sb, host) = owner_fixture();
    host.record_errors.lock().unwrap().push_back((
        is_publish,
        OrbitError::Store("journal rejected the handoff".into()),
    ));
    let failed = land(&host).expect_err("a permanent store error fails the run");
    assert!(
        matches!(&failed, OrbitError::Execution(m) if m.contains("the landing run failed")),
        "{failed}"
    );
    assert_eq!(host.last_step(), Some(STOP));
}

/// A held landing records no intent and moves nothing; the retry then lands once.
fn assert_held_then_retry_lands_once(host: &LandingHost, held: &OrbitError, base: &str) {
    assert_refused_has(
        held,
        DeliveryRefusal::ForgeObservationUnavailable,
        &["stays in review"],
        "held",
    );
    assert_eq!(git_rev(&host.repo, "main"), base, "nothing landed");
    assert!(
        !host.steps.lock().unwrap().iter().any(is_publish),
        "no intent published"
    );
    land(host).expect("the retry lands once the boundary is free");
    let candidate = host.context.candidate.candidate.commit.clone();
    assert_eq!(git_rev(&host.repo, "main"), candidate);
    let steps = host.steps.lock().unwrap().clone();
    assert_eq!(
        steps.iter().filter(|s| is_publish(s)).count(),
        1,
        "{steps:?}"
    );
    assert_eq!(steps.last(), Some(&Complete));
}

fn a_task_boundary_timeout_while_loading_the_context_holds_the_landing() {
    let (_sb, host, base) = owner_base_fixture();
    host.context_errors
        .lock()
        .unwrap()
        .push_back(task_boundary_busy());
    let held = land(&host).expect_err("the busy boundary stops the context read");
    assert!(
        held.to_string().contains("acquiring task commit boundary"),
        "{held}"
    );
    assert!(host.steps.lock().unwrap().is_empty(), "no stop to record");
    assert!(host.intents.lock().unwrap().is_empty(), "no mutation");
    assert_held_then_retry_lands_once(&host, &held, &base);
}

fn a_task_boundary_that_stays_busy_through_the_stop_still_holds_the_landing() {
    let (_sb, host, base) = owner_base_fixture();
    let mut injected = host.record_errors.lock().unwrap();
    injected.push_back((is_publish, task_boundary_busy()));
    injected.push_back((is_stop, task_boundary_busy()));
    drop(injected);
    let held = land(&host).expect_err("the busy boundary stops the attempt and its stop");
    assert!(
        host.record_errors.lock().unwrap().is_empty(),
        "both injected errors were consumed"
    );
    assert_contains(
        &held.to_string(),
        &[
            "no stop or waiting gate was recorded",
            "`orbit task retry-handoff`",
        ],
        "missing stop",
    );
    assert!(
        host.steps.lock().unwrap().is_empty(),
        "no stop was recorded"
    );
    assert_held_then_retry_lands_once(&host, &held, &base);
}

fn a_permanent_context_error_still_fails_the_landing() {
    let (_sb, host) = owner_fixture();
    host.context_errors
        .lock()
        .unwrap()
        .push_back(OrbitError::Store("handoff record is corrupt".into()));
    let failed = land(&host).expect_err("a permanent store error fails the run");
    assert!(matches!(&failed, OrbitError::Store(_)), "{failed}");
}

fn a_task_boundary_timeout_after_a_write_reconciles_the_intent_before_any_mutation() {
    let (_sb, host) = owner_fixture();
    let candidate = host.context.candidate.candidate.commit.clone();
    host.record_errors
        .lock()
        .unwrap()
        .push_back((is_resolve, task_boundary_busy()));
    let error = land(&host).expect_err("the fast-forward ran but its resolution was not recorded");
    assert!(error.is_lock_busy(), "kept as the failure it is: {error}");
    assert_eq!(git_rev(&host.repo, "main"), candidate, "the write happened");
    assert!(
        matches!(
            host.steps.lock().unwrap().as_slice(),
            [PublishIntent { .. }]
        ),
        "no stop past an open intent"
    );
    let mut context = host.context.clone();
    context.unresolved_merge_intent = Some("handoff-1:local".into());
    let next = LandingHost {
        repo: host.repo.clone(),
        context,
        steps: Mutex::default(),
        intents: Mutex::default(),
        record_errors: Mutex::default(),
        context_errors: Mutex::default(),
        held: AtomicBool::default(),
        unreadable: AtomicBool::default(),
        at_intent: Mutex::default(),
    };
    land(&next).expect("the next attempt reconciles the landed candidate");
    assert!(
        next.intents.lock().unwrap().is_empty(),
        "no further mutation"
    );
    assert!(matches!(
        next.steps.lock().unwrap().as_slice(),
        [ResolveIntent { merged: true, .. }, Complete]
    ));
}

fn a_candidate_that_cannot_fast_forward_records_no_landing_intent() {
    let (_sb, host) = owner_fixture();
    commit_file(
        &host.repo,
        "other.txt",
        "another landing\n",
        "another landing",
    );
    land(&host).expect_err("a diverged landing branch stops the attempt");
    assert!(host.intents.lock().unwrap().is_empty());
    assert_eq!(host.last_step(), Some(Stop { repairable: true }));
}

fn an_already_landed_landing_holds_when_its_evidence_went_stale() {
    let (_sb, host) = owner_fixture();
    let mut ctx = host.context;
    ctx.candidate.candidate = ctx.candidate.base.clone();
    ctx.candidate.delivery = HandoffDelivery::NoDiff {
        evidence: HandoffArtifactRef {
            path: "checkpoint.json".into(),
            sha256: "0".repeat(64),
        },
    };
    let host = StaleEvidenceHost {
        context: ctx,
        steps: Mutex::default(),
        stops: Mutex::default(),
    };
    let err = land(&host).expect_err("stale evidence cannot complete the landing");
    assert_refused_has(
        &err,
        DeliveryRefusal::EvidenceStale,
        &["scope.relations", "the candidate stays in review"],
        "stale evidence",
    );
    assert_eq!(
        *host.steps.lock().unwrap(),
        vec![STOP],
        "one recorded stop, and no completion"
    );
    assert_eq!(host.stops.lock().unwrap().len(), 1);
}

fn a_mismatched_merged_pr_keeps_the_intent_open() {
    let secret = format!("ghp_{}", "a".repeat(36));
    let rows = [
        ("headRefName", "another-branch"),
        ("baseRefName", "another-base"),
        ("headRefOid", "another-commit"),
    ];
    for (field, repl) in rows {
        let sandbox = tempdir().unwrap();
        let mut ctx = pr_context(sandbox.path());
        let id = "handoff-1:42".to_string();
        ctx.unresolved_merge_intent = Some(id.clone());
        let mut status = json!({"state":"MERGED","headRefName":ctx.candidate.source_branch,"baseRefName":ctx.candidate.base_branch,"headRefOid":ctx.candidate.candidate.commit,"mergeCommit":{"oid":"provider-merge"},"futureField":{"transcript":secret}});
        status[field] = json!(repl);
        let host = ReconciliationHost {
            context: Mutex::new(ctx),
            updates: Mutex::default(),
            status,
        };

        for _ in 0..2 {
            let error = land(&host)
                .expect_err("a foreign merged identity cannot complete the handoff")
                .to_string();
            assert_contains(&error, &["delivery_evidence_stale", field, repl], field);
            assert!(!error.contains(&secret));
            assert!(host.updates.lock().unwrap().is_empty());
            let current = ReviewGate::handoff_landing_context(&host, "handoff-1").unwrap();
            assert_eq!(current.unresolved_merge_intent.as_ref(), Some(&id));
        }
    }
}

/// [ORB-14261] Only conflicting or stale base stops are marked repairable.
fn only_a_conflicting_or_stale_base_stops_a_pull_request_for_repair() {
    let rows = [
        ("DIRTY", true),
        ("BEHIND", true),
        ("DRAFT", false),
        (" DIRTY ", false),
    ];
    for (ms, repairable) in rows {
        let host = OpenPullRequestHost::new(ms, json!([]));
        land_now(&host).expect_err("an unmergeable pull request stops the landing");
        assert_steps(&host.steps(), &[Stop { repairable }], ms);
        assert!(
            host.sent_ops().is_empty(),
            "merge state {ms}: no merge sent"
        );
    }
}

/// [ORB-15677] [ORB-15812] An owed hosted check requires explicit success on the pinned head.
fn an_owed_hosted_check_must_pass_before_the_owner_merges() {
    const OWED: &str = "CodeQL / Analyze (rust)";
    let chk = |c: Option<&str>| {
        let st = pick(c.is_some(), "COMPLETED", "IN_PROGRESS");
        let mut run = check_run("Analyze (rust)", "CodeQL", st, c.unwrap_or_default());
        // A suite identity, so the never-failed history below applies to it.
        run["checkSuite"] = json!({
            "app": {"databaseId": 1},
            "workflowRun": {"workflow": {"databaseId": 10}},
        });
        run
    };
    // A complete history with no failed run: a skip or neutral result here
    // passes branch policy, and only the stricter owner-owed rule stops it.
    let never_failed = json!({"pageInfo": {"hasNextPage": false}, "nodes": []});
    let ok = check_run("fast", "CI", "COMPLETED", "SUCCESS");
    let st_ok = json!({"__typename": "StatusContext", "context": OWED, "state": "SUCCESS"});
    // The fixture grants no merge method, so a row whose gate opens stops at the
    // capability read; none reaches `pr.merge`.
    let run = |case: &str, rollup: Value, gate_opens: bool, stop_reason: Option<&str>| {
        let mut host = OpenPullRequestHost::new("CLEAN", rollup);
        host.context.owed_hosted_checks = vec![OWED.into()];
        host.check_suites = Some(never_failed.clone());
        let msg = land_now(&host)
            .expect_err("the fixture never reports a merge")
            .to_string();
        let sent = host.sent_ops();
        assert_eq!(
            sent.iter().any(|op| op == "pr.merge_capabilities"),
            gate_opens,
            "{case}: {sent:?} {msg}"
        );
        assert!(
            !sent.iter().any(|op| op == "pr.merge"),
            "{case}: no merge is sent: {sent:?}"
        );
        assert_steps(&host.steps(), &[STOP], case);
        match stop_reason {
            None => assert!(
                msg.contains("no permitted merge method") && !msg.contains(OWED),
                "{case}: {msg}"
            ),
            Some(r) => assert!(msg.contains(OWED) && msg.contains(r), "{case}: {msg}"),
        }
    };
    let p = Some("not yet passed");
    run("passed", json!([ok, chk(Some("SUCCESS"))]), true, None);
    run("skipped", json!([ok, chk(Some("SKIPPED"))]), false, p);
    run("neutral", json!([ok, chk(Some("NEUTRAL"))]), false, p);
    run(
        "failed",
        json!([ok, chk(Some("FAILURE"))]),
        false,
        Some("failed"),
    );
    run("running", json!([ok, chk(None)]), false, p);
    run("absent", json!([ok]), false, p);
    run("status context passed", json!([ok, st_ok]), true, None);

    let (_sb, mut host) = owner_fixture();
    host.context.owed_hosted_checks = vec![OWED.into()];
    let tip = git_rev(&host.repo, "main");
    let err = land(&host).expect_err("no hosted CI runs a local candidate");
    assert!(err.to_string().contains(OWED), "{err}");
    assert_eq!(*host.steps.lock().unwrap(), vec![STOP]);
    assert_eq!(git_rev(&host.repo, "main"), tip, "nothing landed");
}

fn pending_policy(head: &str, status: &str, required: bool) -> Value {
    json!({"pull_request":{"headRefOid":head,"commits":{"nodes":[{"commit":{"oid":head,"statusCheckRollup":{"contexts":{"pageInfo":{"hasNextPage":false},"nodes":[{"__typename":"CheckRun","name":"clippy","status":status,"conclusion":pick(status=="COMPLETED","SUCCESS",""),"isRequired":required,"checkSuite":{"workflowRun":{"workflow":{"name":"CI"}}}}]}}}}]}}})
}

fn completed_check_policy(head: &str, conclusion: &str, failed_history: Option<&[&str]>) -> Value {
    let mut policy = pending_policy(head, "COMPLETED", true);
    policy["effective_rules"] = json!([]);
    policy["classic_protection"] = json!({"absent": true});
    policy["pull_request"]["baseRefName"] = json!("main");
    policy["pull_request"]["baseRef"] = json!({
        "branchProtectionRule": {
            "requiredStatusChecks": [{"context": "clippy", "app": null}]
        }
    });
    let commit = &mut policy["pull_request"]["commits"]["nodes"][0]["commit"];
    commit["statusCheckRollup"]["contexts"]["nodes"][0]["conclusion"] = json!(conclusion);
    let suite = &mut commit["statusCheckRollup"]["contexts"]["nodes"][0]["checkSuite"];
    suite["app"] = json!({"databaseId": 1});
    suite["workflowRun"]["workflow"]["databaseId"] = json!(10);
    if let Some(failed_names) = failed_history {
        let failed_runs: Vec<_> = failed_names
            .iter()
            .map(|name| json!({"name":name,"conclusion":"FAILURE"}))
            .collect();
        policy["pull_request"]["commits"]["nodes"][0]["commit"]["checkSuites"] = json!({
            "pageInfo":{"hasNextPage":false},
            "nodes":[{
                "app":{"databaseId":1},
                "workflowRun":{"workflow":{"databaseId":10,"name":"CI"}},
                "checkRuns":{"pageInfo":{"hasNextPage":false},"nodes":failed_runs}
            }],
        });
    }
    policy
}

fn pending_forge(
    obs: Vec<Value>,
    make_policies: impl FnOnce(&str) -> Vec<Value>,
) -> (TempDir, FakeForge, String) {
    let (sandbox, forge, head, _) = passed_forge();
    let policies = make_policies(&head);
    forge.with_state(|s| {
        s.observations = obs.into();
        s.policies = policies.into();
    });
    (sandbox, forge, head)
}

fn blocked_aggregate() -> Value {
    obs(
        "BLOCKED",
        json!([check_run("CodeQL", "", "COMPLETED", "NEUTRAL")]),
    )
}

fn unchanged_pending_checks_back_off_to_120_seconds_and_a_change_resets() {
    fn drive(observations: Vec<Value>, max_wait: u64) -> (String, Vec<u64>) {
        let (_sb, forge, _) = pending_forge(observations, |head| {
            vec![pending_policy(head, "COMPLETED", false)]
        });
        let clock = Rc::new(Cell::new(1_000_000_u64));
        let (now, waited) = (clock.clone(), clock.clone());
        let waits = Rc::new(RefCell::new(Vec::new()));
        let recorded = waits.clone();
        let result = with_prerequisite_clock(
            move || now.get(),
            |_, _| {},
            || {
                with_vcs_retry_wait(
                    move |duration| {
                        let millis = u64::try_from(duration.as_millis()).expect("wait fits u64");
                        recorded.borrow_mut().push(millis / 1000);
                        waited.set(waited.get().saturating_add(millis));
                    },
                    || {
                        land_with(
                            &forge,
                            json!({
                                "max_wait_seconds": max_wait,
                                "poll_interval_seconds": 30
                            }),
                        )
                    },
                )
            },
        );
        forge.assert_none(&["pr.merge"], "pending checks do not merge");
        (
            result
                .expect_err("the landing budget still ends the wait")
                .to_string(),
            waits.borrow().clone(),
        )
    }

    let running = json!({
        "mergeStateStatus": "BLOCKED",
        "statusCheckRollup": [{
            "name": "clippy",
            "workflowName": "CI",
            "status": "IN_PROGRESS"
        }]
    });
    let (err, waits) = drive(vec![running.clone()], 330);
    assert_contains(&err, &["within 330s", "CI / clippy"], "backoff budget");
    assert_eq!(waits, [30, 60, 120, 120]);

    let queued = json!({
        "mergeStateStatus": "BLOCKED",
        "statusCheckRollup": [{
            "name": "clippy",
            "workflowName": "CI",
            "status": "QUEUED"
        }]
    });
    let (err, waits) = drive(vec![running.clone(), running, queued], 180);
    assert_contains(&err, &["within 180s"], "reset budget");
    assert_eq!(waits, [30, 60, 30, 60]);
}

fn completion_hold_rule_added_while_waiting_stops_merge_with_and_without_approval() {
    use orbit_engine::RuntimeHostRunSettings;
    use orbit_types::workflow::{
        CompletionHold, CompletionHoldField, CompletionHoldRule, current_completion_hold,
    };

    for approved in [false, true] {
        let (_sb, mut forge, _) = pending_forge(
            vec![blocked_aggregate(), json!({"mergeStateStatus":"CLEAN"})],
            |h| {
                vec![
                    pending_policy(h, "QUEUED", true),
                    pending_policy(h, "COMPLETED", true),
                ]
            },
        );
        let base = forge.context.candidate.base.commit.clone();
        forge.with_state(|state| {
            let last = state.policies.back().unwrap().clone();
            state.policies.push_back(last);
            for policy in &mut state.policies {
                policy["pull_request"]["baseRef"] = json!({"target":{"oid":base}});
            }
        });
        forge.context.owner_distributed_completion_done = true;
        let initial_retry_policy = forge.ci_retry_policy;
        let (startup_rules, updated_rules) = if approved {
            let first: CompletionHoldRule = serde_json::from_value(json!({
                "name": "initial",
                "tags": ["security"],
            }))
            .unwrap();
            let second: CompletionHoldRule = serde_json::from_value(json!({
                "name": "added-during-wait",
                "paths": ["*.txt"],
            }))
            .unwrap();
            forge.context.approved_hold = Some(CompletionHold {
                rule: "initial".into(),
                field: CompletionHoldField::Tags,
                pattern: "security".into(),
                matched: "security".into(),
                matched_task_id: None,
                run_id: "previous".into(),
            });
            (vec![first.clone()], vec![first, second])
        } else {
            let added = serde_json::from_value(json!({
                "name": "added-during-wait",
                "paths": ["*.txt"],
            }))
            .unwrap();
            (vec![], vec![added])
        };
        forge.rules = startup_rules.clone();
        let live_rules = forge.live_rules.clone();
        let rules_to_add = updated_rules.clone();
        let (result, waited) = land_with_logical_clock(&forge, 15, 5, move |_| {
            *live_rules.lock().unwrap() = Some(Ok(rules_to_add.clone()));
        });
        let err = result.expect_err("rule added while waiting must stop merge");
        assert!(
            waited > 0,
            "expected check wait before merge (approved={approved}): {err}"
        );
        assert_delivery_refused(
            &err,
            DeliveryRefusal::CompletionHeld,
            &format!("approved={approved}"),
        );
        let history = forge.history.lock().unwrap();
        let held = current_completion_hold(TaskStatus::Review, &history)
            .expect("completion_hold recorded");
        assert_eq!(held.rule, "added-during-wait");
        assert_eq!(held.field, CompletionHoldField::Paths);
        assert_eq!(held.matched, "work.txt");
        assert!(
            !forge
                .steps()
                .iter()
                .any(|step| matches!(step, PublishIntent { .. })),
            "no merge intent may be published (approved={approved})"
        );
        forge.assert_sent("pr.merge", 0, "rule added during wait");
        // Other settings and startup snapshot stay as they were at start.
        let settings = forge.run_settings();
        assert_eq!(settings.completion_hold_rules, startup_rules);
        assert_eq!(
            settings.pr_config.ci_infrastructure_retry,
            initial_retry_policy
        );
    }
}

fn unreadable_completion_hold_config_before_merge_stops_landing() {
    use orbit_engine::RuntimeHostRunSettings;
    use orbit_types::workflow::{CompletionHold, CompletionHoldField, current_completion_hold};

    for approved in [false, true] {
        let (_sb, mut forge, _) = pending_forge(
            vec![blocked_aggregate(), json!({"mergeStateStatus":"CLEAN"})],
            |h| {
                vec![
                    pending_policy(h, "QUEUED", true),
                    pending_policy(h, "COMPLETED", true),
                ]
            },
        );
        let base = forge.context.candidate.base.commit.clone();
        forge.with_state(|state| {
            let last = state.policies.back().unwrap().clone();
            state.policies.push_back(last);
            for policy in &mut state.policies {
                policy["pull_request"]["baseRef"] = json!({"target":{"oid":base}});
            }
        });
        forge.context.owner_distributed_completion_done = true;
        let initial_retry_policy = forge.ci_retry_policy;
        let startup_rules: Vec<orbit_types::workflow::CompletionHoldRule> = if approved {
            let first = serde_json::from_value(json!({
                "name": "initial",
                "tags": ["security"],
            }))
            .unwrap();
            forge.context.approved_hold = Some(CompletionHold {
                rule: "initial".into(),
                field: CompletionHoldField::Tags,
                pattern: "security".into(),
                matched: "security".into(),
                matched_task_id: None,
                run_id: "previous".into(),
            });
            vec![first]
        } else {
            vec![]
        };
        forge.rules = startup_rules.clone();
        let live_rules = forge.live_rules.clone();
        let (result, waited) = land_with_logical_clock(&forge, 15, 5, move |_| {
            *live_rules.lock().unwrap() = Some(Err("config.toml is unreadable".into()));
        });
        let err = result.expect_err("unreadable config must stop landing");
        assert!(
            waited > 0,
            "expected check wait before merge (approved={approved}): {err}"
        );
        assert!(
            err.to_string().contains("config.toml is unreadable"),
            "unexpected error (approved={approved}): {err}"
        );
        let history = forge.history.lock().unwrap();
        assert!(
            current_completion_hold(TaskStatus::Review, &history).is_none(),
            "unreadable config stops without recording a completion hold"
        );
        forge.assert_step(STOP, "unreadable config records a non-repairable stop");
        assert!(
            !forge
                .steps()
                .iter()
                .any(|step| matches!(step, PublishIntent { .. })),
            "no merge intent may be published (approved={approved})"
        );
        forge.assert_sent("pr.merge", 0, "unreadable config before merge");
        let settings = forge.run_settings();
        assert_eq!(settings.completion_hold_rules, startup_rules);
        assert_eq!(
            settings.pr_config.ci_infrastructure_retry,
            initial_retry_policy
        );
    }
}

fn approval_consumes_one_match_even_when_checks_wait() {
    use orbit_types::workflow::CompletionHoldField::{ComplexityAtLeast, Paths, Tags, Types};
    use orbit_types::workflow::{CompletionHold, current_completion_hold};
    for (field, pattern, matched, rule, second, other) in [
        (
            Paths,
            "*.txt",
            "work.txt",
            json!({"paths":["*.txt"]}),
            json!({"paths":["work.txt"]}),
            Paths,
        ),
        (
            ComplexityAtLeast,
            "medium",
            "hard",
            json!({"complexity_at_least":"medium"}),
            json!({"types":["bug"]}),
            Types,
        ),
        (
            Types,
            "bug",
            "bug",
            json!({"types":["bug"]}),
            json!({"tags":["security"]}),
            Tags,
        ),
        (
            Tags,
            "security",
            "security",
            json!({"tags":["security"]}),
            json!({"tags":["late"]}),
            Tags,
        ),
    ] {
        for separate in [true, false] {
            let (_sb, mut forge, _) = pending_forge(
                vec![blocked_aggregate(), json!({"mergeStateStatus":"CLEAN"})],
                |h| {
                    vec![
                        pending_policy(h, "QUEUED", true),
                        pending_policy(h, "COMPLETED", true),
                    ]
                },
            );
            let base = forge.context.candidate.base.commit.clone();
            forge.with_state(|state| {
                let last = state.policies.back().unwrap().clone();
                state.policies.push_back(last);
                for policy in &mut state.policies {
                    policy["pull_request"]["baseRef"] = json!({"target":{"oid":base}});
                }
            });
            forge.context.owner_distributed_completion_done = true;
            forge.context.approved_hold = Some(CompletionHold {
                rule: "first".into(),
                field,
                pattern: pattern.into(),
                matched: matched.into(),
                matched_task_id: None,
                run_id: "previous".into(),
            });
            let mut first = rule.clone();
            first["name"] = json!("first");
            let mut next = second.clone();
            if separate {
                next["name"] = json!("second");
                forge.rules = serde_json::from_value(json!([first, next])).unwrap();
            } else {
                for (key, value) in next.as_object().unwrap() {
                    if let Some(values) = first[key].as_array_mut() {
                        values.extend(value.as_array().unwrap().clone());
                    } else {
                        first[key] = value.clone();
                    }
                }
                forge.rules = serde_json::from_value(json!([first])).unwrap();
            }
            let late = forge.extra_tag.clone();
            let (result, waited) = land_with_logical_clock(&forge, 15, 5, move |_| {
                late.store(1, Ordering::SeqCst);
            });
            let err = result.unwrap_err();
            if field == Tags {
                assert!(waited > 0, "{err}");
            }
            let history = forge.history.lock().unwrap();
            let held = current_completion_hold(TaskStatus::Review, &history)
                .unwrap_or_else(|| panic!("{field:?} {err}"));
            assert_eq!(held.rule, if separate { "second" } else { "first" });
            assert_eq!(held.field, other);
            assert_ne!(held.pattern, pattern);
            assert!(
                !forge
                    .steps()
                    .iter()
                    .any(|step| matches!(step, PublishIntent { .. }))
            );
            forge.assert_sent("pr.merge", 0, "held");
        }
    }
}

fn approved_held_pull_request_survives_moved_base_and_keeps_all_guards() {
    use orbit_types::task::{
        DECISION_REQUESTED_EVENT, DecisionAnswer, DecisionBinding, DecisionGate, DecisionRequest,
    };
    use orbit_types::workflow::{CompletionHold, CompletionHoldField, current_completion_hold};

    let setup = || {
        let (sb, mut forge, head, orig_base) = passed_forge();
        // Advance the base branch past the commit the candidate was built on.
        commit_file(&forge.repo, "unrelated.txt", "main moved\n", "advance base");
        let moved_base = git_rev(&forge.repo, "main");
        assert_ne!(moved_base, orig_base);
        forge.context.owner_distributed_completion_done = true;
        forge.rules = serde_json::from_value(json!([{
            "name": "sensitive",
            "tags": ["security"],
        }]))
        .unwrap();
        forge.context.approved_hold = Some(CompletionHold {
            rule: "sensitive".into(),
            field: CompletionHoldField::Tags,
            pattern: "security".into(),
            matched: "security".into(),
            matched_task_id: None,
            run_id: "previous".into(),
        });
        let mut policy = pending_policy(&head, "COMPLETED", true);
        policy["pull_request"]["baseRef"] = json!({"target": {"oid": moved_base}});
        forge.with_state(|s| {
            s.policies.push_back(policy.clone());
            s.policies.push_back(policy);
        });
        (sb, forge, head, moved_base)
    };

    // 1. Base moved on, head unchanged, required checks green -> merges without updating branch.
    {
        let (_sb, forge, _head, _moved_base) = setup();
        assert_landed(land_now(&forge), "moved base merges with approved hold");
        forge.assert_sent("pr.merge", 1, "moved base merges");
        forge.assert_none(&["pr.update_branch"], "never updates approved branch");
    }

    // 2. Changed head after base moved -> stops as stale, no merge, no branch update.
    {
        let (_sb, forge, _head, _moved_base) = setup();
        let other_head = "deadbeefdeadbeefdeadbeefdeadbeefdeadbeef";
        forge.with_state(|s| {
            s.observations.push_back(json!({"headRefOid": other_head}));
        });
        let err = land_now(&forge).unwrap_err();
        assert_delivery_refused(&err, DeliveryRefusal::EvidenceStale, "changed head");
        forge.assert_none(NO_MERGE_OR_UPDATE, "changed head");
    }

    // 3a. Changed base branch name in pr.status after base moved -> stops as stale.
    {
        let (_sb, forge, _head, _moved_base) = setup();
        forge.with_state(|s| {
            s.observations.push_back(json!({"baseRefName": "release"}));
        });
        let err = land_now(&forge).unwrap_err();
        assert_delivery_refused(&err, DeliveryRefusal::EvidenceStale, "changed base name");
        forge.assert_none(NO_MERGE_OR_UPDATE, "changed base name");
    }

    // 3b. Changed base branch name in pr.required_checks -> stops as stale.
    {
        let (_sb, forge, _head, _moved_base) = setup();
        forge.with_state(|s| {
            for p in &mut s.policies {
                p["pull_request"]["baseRefName"] = json!("release");
            }
        });
        let err = land_now(&forge).unwrap_err();
        assert_delivery_refused(&err, DeliveryRefusal::EvidenceStale, "retargeted base");
        forge.assert_none(NO_MERGE_OR_UPDATE, "retargeted base");
    }

    // 4. Conflict after base moved -> stops as landing conflict, no merge or update.
    {
        let (_sb, forge, _head, _moved_base) = setup();
        forge.with_state(|s| s.merge_states.push_back("DIRTY"));
        let err = land_now(&forge).unwrap_err();
        assert_delivery_refused(&err, DeliveryRefusal::LandingConflict, "conflict");
        forge.assert_none(NO_MERGE_OR_UPDATE, "conflict");
    }

    // 5. Pending required check after base moved -> stops without merging or updating.
    {
        let (_sb, forge, head, moved_base) = setup();
        let pend = json!({
            "mergeStateStatus": "BLOCKED",
            "statusCheckRollup": [{
                "name": "clippy",
                "workflowName": "CI",
                "status": "IN_PROGRESS",
            }],
        });
        let mut pend_policy = pending_policy(&head, "IN_PROGRESS", true);
        pend_policy["pull_request"]["baseRef"] = json!({"target": {"oid": moved_base}});
        forge.with_state(|s| {
            s.observations = vec![pend].into();
            s.policies = vec![pend_policy].into();
        });
        let (res, _) = land_poll(&forge, 10, 5);
        assert!(res.is_err(), "pending check must not merge");
        forge.assert_none(NO_MERGE_OR_UPDATE, "pending check");
    }

    // 6. Failed required check after base moved -> stops without merging or updating.
    {
        let (_sb, forge, head, _moved_base) = setup();
        let candidate_fail = "Run cargo clippy\n\
             error[E0425]: broken candidate\n\
             --> work.txt:1:1\n\
             ##[error]Process completed with exit code 101.";
        forge.job(&head, failed(1, 11, candidate_fail));
        forge.with_state(|s| s.policies.clear());
        assert!(land_now(&forge).is_err(), "failed check must not merge");
        forge.assert_none(NO_MERGE_OR_UPDATE, "failed check");
    }

    // 7. Second matching rule after base moved -> holds on second rule (diff vs built base).
    {
        let (_sb, mut forge, _head, _moved_base) = setup();
        forge.rules = serde_json::from_value(json!([
            {"name": "sensitive", "tags": ["security"]},
            {"name": "protected-work", "paths": ["*.txt"]},
        ]))
        .unwrap();
        let err = land_now(&forge).unwrap_err();
        assert_delivery_refused(&err, DeliveryRefusal::CompletionHeld, "second rule");
        let history = forge.history.lock().unwrap();
        let held = current_completion_hold(TaskStatus::Review, &history).unwrap();
        assert_eq!(held.rule, "protected-work");
        assert_eq!(held.matched, "work.txt");
        forge.assert_none(NO_MERGE_OR_UPDATE, "second rule");
    }

    // 8. Open decision after base moved -> stops held, no merge or update.
    {
        let (_sb, forge, _head, _moved_base) = setup();
        let task = forge.get_task(TASK_ID).unwrap();
        let request = DecisionRequest::new(
            TASK_ID.to_string(),
            DecisionGate::AgentRequest,
            vec![
                DecisionAnswer::plain("accept", "Accept", "Proceed"),
                DecisionAnswer::plain("hold", "Hold", "Keep held"),
            ],
            DecisionBinding::for_task(&task, None),
            "agent_request".into(),
            chrono::Utc::now(),
        );
        let mut entry =
            TaskHistoryEntry::new(chrono::Utc::now(), "system", DECISION_REQUESTED_EVENT);
        entry.note = Some(serde_json::to_string(&request).unwrap());
        forge.push_history(entry);
        let err = land_now(&forge).unwrap_err();
        assert_delivery_refused(&err, DeliveryRefusal::CompletionHeld, "open decision");
        assert_contains(&err.to_string(), &["operator decision"], "open decision");
        forge.assert_none(NO_MERGE_OR_UPDATE, "open decision");
    }

    // 9. Task hold after base moved -> stops with TaskHeld, no merge or update.
    {
        let (_sb, forge, _head, _moved_base) = setup();
        forge.with_state(|s| s.held = true);
        let err = land_now(&forge).unwrap_err();
        assert_delivery_refused(&err, DeliveryRefusal::TaskHeld, "task hold");
        forge.assert_none(NO_MERGE_OR_UPDATE, "task hold");
    }

    // 10. Base moves again between verdict and last base read -> confirm_merge_base stops it.
    {
        let (_sb, forge, _head, _moved_base) = setup();
        forge.with_state(|s| s.base_move = Some("advance"));
        let err = land_now(&forge).unwrap_err();
        assert_delivery_refused(&err, DeliveryRefusal::EvidenceStale, "last base read");
        forge.assert_none(NO_MERGE_OR_UPDATE, "last base read");
    }

    // 11. Branch reported BEHIND after base moved -> Orbit still never updates the branch.
    {
        let (_sb, forge, _head, _moved_base) = setup();
        forge.with_state(|s| s.merge_states.push_back("BEHIND"));
        assert!(land_now(&forge).is_err(), "behind branch stops");
        forge.assert_none(NO_MERGE_OR_UPDATE, "behind branch");
    }
}

fn owner_landing_waits_for_exact_required_checks_before_one_verified_merge() {
    let obs = vec![
        blocked_aggregate(),
        blocked_aggregate(),
        json!({"mergeStateStatus":"CLEAN"}),
    ];
    let (_sb, forge, _) = pending_forge(obs, |h| {
        vec![
            pending_policy(h, "QUEUED", true),
            pending_policy(h, "IN_PROGRESS", true),
            pending_policy(h, "COMPLETED", true),
        ]
    });
    let (result, waits) = land_poll(&forge, 15, 5);
    assert_landed(
        result,
        "BLOCKED with conclusive exact-head required pending must wait",
    );
    assert_eq!(waits, [5, 5]);
    // Three verdict reads, then the head-bound and policy rereads of the base
    // immediately before the merge.
    forge.assert_sent("pr.required_checks", 6, "exact");
    forge.assert_sent("pr.status", 4, "exact");
    forge.assert_sent("pr.merge", 1, "exact");
    let ops = forge.ops.lock().unwrap();
    let dl: Vec<u64> = ops
        .iter()
        .filter(|(op, _)| matches!(op.as_str(), "pr.status" | "pr.required_checks"))
        .map(|(_, i)| {
            i["deadline_ms"]
                .as_u64()
                .expect("poll reads carry deadline")
        })
        .collect();
    assert_eq!(dl.len(), 10);
    assert!(
        dl.iter().all(|d| *d == dl[0]),
        "deadline never resets: {dl:?}"
    );
    let merge = ops.iter().position(|(op, _)| op == "pr.merge").unwrap();
    let pre = ops[..merge]
        .iter()
        .filter(|(op, _)| op == "pr.status")
        .count();
    assert_eq!(pre, 3, "no merge before checks settle");
    let id = "handoff-1:42".to_string();
    let p = PublishIntent {
        intent_id: id.clone(),
    };
    let r = ResolveIntent {
        intent_id: id,
        merged: true,
    };
    assert_steps(&forge.steps(), &[p, r, Complete], "exact");
}

fn owner_landing_waits_out_pending_only_block_before_checks_pass() {
    for passes in [true, false] {
        let pend = json!({"mergeStateStatus":"BLOCKED","statusCheckRollup":[{"name":"clippy","workflowName":"CI","status":"IN_PROGRESS"}]});
        let obs = pick(
            passes,
            vec![
                pend.clone(),
                pend.clone(),
                json!({"mergeStateStatus":"CLEAN"}),
            ],
            vec![pend],
        );
        let (_sb, forge, _) = pending_forge(obs, |h| vec![pending_policy(h, "COMPLETED", false)]);
        // An unchanged pending rollup doubles 5s to 10s. The passing case needs
        // room for that second wait and the following clean read.
        let max_wait = pick(passes, 20, 15);
        let (result, waits) = land_poll(&forge, max_wait, 5);
        if passes {
            assert_landed(result, "pending-only BLOCKED must keep waiting");
            assert_eq!(waits, [5, 10]);
            forge.assert_sent("pr.merge", 1, "checks passed");
            assert_eq!(forge.steps().last(), Some(&Complete));
        } else {
            let err = result.unwrap_err().to_string();
            assert_eq!(
                evidence_of(&forge)["waiting_gate"],
                "required_checks_pending"
            );
            // [ORB-22485] The rollup-only wait names its running checks.
            assert_contains(
                &err,
                &["within 15s", "CI / clippy", "still running"],
                "deadline",
            );
            assert_eq!(waits, [5, 10]);
            forge.assert_none(&["pr.merge"], "checks still pending");
            forge.assert_step(STOP, "deadline");
        }
        forge.assert_none(NO_RERUN_OR_UPDATE, "pending only");
    }
}

/// [ORB-16339] Wait for unreported required checks named by branch policy; unreadable gets grace polls.
fn owner_landing_waits_for_required_checks_the_head_has_not_reported() {
    let u = || json!({"mergeStateStatus":"BLOCKED","statusCheckRollup":[]});
    let miss = json!({"gates_passed":false,"required":[{"context":"clippy","app_id":null}],"missing":[{"context":"clippy","app_id":null}]});
    let run = |case: &str,
               appears: bool,
               auth: bool,
               max_wait: u64,
               exp: usize,
               stop: Option<&str>| {
        let obs = pick(
            appears,
            vec![u(), u(), json!({"mergeStateStatus":"CLEAN"})],
            vec![u()],
        );
        let (_sb, forge, _) = pending_forge(obs, |h| {
            let p = json!({"pull_request":{"headRefOid":h,"commits":{"nodes":[{"commit":{"oid":h,"statusCheckRollup":null}}]}}});
            vec![p]
        });
        let gate = pick(auth, json!("auth"), miss.clone());
        forge.with_state(|s| s.gates = vec![gate].into());
        let (result, waits) = land_poll(&forge, max_wait, 5);
        assert_eq!(waits.len(), exp, "{case}: {result:?}");
        forge.assert_sent("ci.current_gates", pick(auth, 5, 2), case);
        match stop {
            None => {
                assert_landed(result, case);
                forge.assert_sent("pr.merge", 1, case);
            }
            Some(reason) => {
                assert_contains(&result.unwrap_err().to_string(), &[reason], case);
                forge.assert_none(&["pr.merge"], case);
                forge.assert_step(STOP, case);
            }
        }
    };
    let s1 = "within 10s (required checks the head has not reported: clippy)";
    let s2 = "required reviews or checks are not satisfied";
    run("appears", true, false, 20, 2, None);
    run("never", false, false, 10, 2, Some(s1));
    run("unreadable", false, true, 60, 4, Some(s2));
}

fn check_pending_refusal(
    forge: &FakeForge,
    case: &str,
    head: &str,
    reason: &str,
    err: &str,
) -> (String, Value) {
    forge.assert_step(STOP, case);
    let updates = forge.updates.lock().unwrap();
    let stopped = updates.last().unwrap();
    assert!(
        stopped.observed.is_none(),
        "diagnostics never carry candidate authority"
    );
    let ev: Value = serde_json::from_str(&stopped.evidence).unwrap();
    assert_eq!(ev["schema_version"], 1, "{case}: {ev}");
    assert_eq!(ev["kind"], "owner_landing_refusal");
    assert_eq!(ev["repairable"], false);
    let ev_reason = ev["reason"]["value"].as_str().unwrap();
    assert!(ev_reason.contains(reason), "{case}: {ev_reason}");
    if case == "optional" {
        assert_contains(err, &["optional", "still running"], case);
        assert_contains(ev_reason, &["optional", "still running"], case);
    }
    assert_eq!(ev["accepted"]["candidate"]["value"], head);
    assert_eq!(ev["emission_proof"]["state"], "not_collected");
    assert_eq!(ev["workflow_prerequisites"]["state"], "not_collected");
    (stopped.evidence.clone(), ev)
}

/// [ORB-39484] The cached-Pending fast path in `checked_pr_state` applies
/// `!owed_pending` just like the fresh path: when a reused BLOCKED poll still
/// has an owed hosted check pending, `forge_holds_pending` stays false.
fn cached_pending_reused_poll_applies_not_owed_pending() {
    for owed_pending in [true, false] {
        let pend = json!({
            "mergeStateStatus": "BLOCKED",
            "statusCheckRollup": [
                {"__typename": "StatusContext", "context": "ci", "state": "PENDING"},
                {"__typename": "StatusContext", "context": "owed-check", "state": "PENDING"}
            ]
        });
        let (_sb, mut forge, _) = pending_forge(vec![pend.clone(), pend], |h| {
            let nodes = json!([
                {"__typename": "StatusContext", "context": "ci",
                 "state": "PENDING", "isRequired": true},
                {"__typename": "StatusContext", "context": "owed-check",
                 "state": "PENDING", "isRequired": false}
            ]);
            vec![
                json!({"pull_request": {"headRefOid": h, "commits": {"nodes": [{
                    "commit": {"oid": h, "statusCheckRollup": {"contexts": {
                        "pageInfo": {"hasNextPage": false}, "nodes": nodes
                    }}}
                }]}}}),
            ]
        });
        if owed_pending {
            forge.context.owed_hosted_checks = vec!["owed-check".into()];
        }
        let (result, _waits) = land_poll(&forge, 10, 5);
        assert!(
            result.is_err(),
            "owed_pending={owed_pending}: hits deadline"
        );
        forge.assert_sent("pr.required_checks", 1, "second poll reuses cache");
        let ev = evidence_of(&forge);
        assert_eq!(
            ev["observation"]["required_checks"]["reused"],
            json!(true),
            "owed_pending={owed_pending}: {ev}"
        );
        assert_eq!(
            ev["observation"]["unreported_wait"]["forge_holds_pending"],
            json!(!owed_pending),
            "owed_pending={owed_pending}: cached-Pending must apply !owed_pending: {ev}"
        );
    }
}

/// Controls share the public accepted-candidate setup, without real sleeps.
#[allow(clippy::print_stderr)] // Identify each control in isolated child failure output.
fn owner_landing_pending_evidence_never_extends_refusal_or_merge_authority() {
    const CASES: &str = "optional empty_contexts null_contexts missing_contexts bounded_redacted \
        bounded_reason optional_failed_required_pending administrative review review_failed \
        draft_failed contradiction_failed missing_state changes_requested unknown_review \
        null_rollup unreadable_rollup auth foreign_policy foreign_commit missing_policy missing_policy_head \
        truncated unknown_check contradiction head_changed base_changed policy_changed timeout \
        changing_checks_timeout cancelled owed neutral skipped owed_absent owed_foreign \
        required_neutral required_skipped";
    const ZERO_READS: &str = "review review_failed draft_failed contradiction_failed \
        missing_state changes_requested unknown_review unreadable_rollup contradiction bounded_reason";
    let secret = format!("ghp_{}", "a".repeat(36));
    let clippy_chk = |st: &str, conc: &str| json!([check_run("clippy", "CI", st, conc)]);
    for case in CASES.split_whitespace() {
        eprintln!("pending evidence control: {case}");
        let (_sb, mut f, head) = pending_forge(vec![blocked_aggregate()], |_| vec![]);
        let (mut patch, mut pol) = (
            blocked_aggregate(),
            pending_policy(&head, "IN_PROGRESS", true),
        );
        let (mut after, mut next_pol, mut exp_w, mut merges, mut reason) =
            (None, None, 0, false, "cannot be merged");
        match case {
            "empty_contexts" => {
                patch["statusCheckRollup"] = json!([]);
                *policy_nodes(&mut pol) = json!([]);
            }
            "null_contexts" => policy_commit(&mut pol)["statusCheckRollup"] = Value::Null,
            "missing_contexts" => rm_key(policy_commit(&mut pol), "statusCheckRollup"),
            "bounded_reason" => {
                (patch["mergedAt"], reason) = (
                    json!(format!("{secret}{}", "界".repeat(5000))),
                    "contradictory",
                )
            }
            "bounded_redacted" => {
                let big = format!("{secret} {}", "界".repeat(800));
                // NEUTRAL keeps this redaction case an immediate blocked refusal [ORB-22350].
                let mk = |c, req: Option<bool>| {
                    (0..40)
                        .map(|_| {
                            req.map_or_else(
                    || json!({"name":big,"status":"COMPLETED","conclusion":c}),
                    |r| json!({"name":big,"status":"COMPLETED","conclusion":c,"isRequired":r}),
                )
                        })
                        .collect::<Vec<_>>()
                };
                patch["statusCheckRollup"] = json!(mk("NEUTRAL", None));
                pol["transcript"] = json!("untrusted-raw-payload-sentinel");
                *policy_nodes(&mut pol) = json!(mk("SUCCESS", Some(true)));
            }
            "optional" => {
                pol = pending_policy(&head, "IN_PROGRESS", false);
                patch["statusCheckRollup"] = json!([{"name":"optional","status":"QUEUED"}]);
                (exp_w, reason) = (2, "within 10s");
            }
            "optional_failed_required_pending" => {
                patch["statusCheckRollup"] = json!([{"name":"clippy","workflowName":"CI","status":"IN_PROGRESS"},{"name":"coverage","status":"COMPLETED","conclusion":"FAILURE"}]);
                (exp_w, reason) = (2, "within 10s");
            }
            "administrative" => pol = pending_policy(&head, "COMPLETED", true),
            "review" => patch["reviewDecision"] = json!("REVIEW_REQUIRED"),
            "missing_state" => (patch["state"], reason) = (Value::Null, "unavailable"),
            "review_failed" | "draft_failed" | "contradiction_failed" => {
                f.context.owed_hosted_checks = vec!["CI / clippy".into()];
                patch["statusCheckRollup"] = clippy_chk("COMPLETED", "FAILURE");
                match case {
                    "review_failed" => patch["reviewDecision"] = json!("REVIEW_REQUIRED"),
                    "draft_failed" => patch["mergeStateStatus"] = json!("DRAFT"),
                    _ => {
                        (patch["mergedAt"], reason) =
                            (json!("2026-10-15T00:00:00Z"), "contradictory")
                    }
                }
            }
            "changes_requested" => patch["reviewDecision"] = json!("CHANGES_REQUESTED"),
            "unknown_review" => patch["reviewDecision"] = json!(42),
            // [ORB-30362] A null rollup is a head with no check reported yet.
            "null_rollup" => {
                (patch["statusCheckRollup"], exp_w, reason) = (Value::Null, 2, "within 10s")
            }
            "unreadable_rollup" => {
                (patch["statusCheckRollup"], reason) = (
                    json!({"unexpected": true}),
                    "status check rollup is unreadable",
                )
            }
            "auth" => (pol, reason) = (json!("auth"), "HTTP 401"),
            "foreign_policy" => {
                (pol, reason) = (pending_policy("foreign", "QUEUED", true), "current head")
            }
            "foreign_commit" => {
                (policy_commit(&mut pol)["oid"], reason) = (json!("foreign"), "current head")
            }
            "missing_policy" => (pol, reason) = (json!({}), "no pull request"),
            "required_neutral" | "required_skipped" => {
                pol = pending_policy(&head, "COMPLETED", true);
                policy_first(&mut pol)["conclusion"] =
                    json!(pick(case == "required_neutral", "NEUTRAL", "SKIPPED"));
            }
            "missing_policy_head" => {
                rm_key(&mut pol["pull_request"], "headRefOid");
                reason = "current head";
            }
            "truncated" => {
                policy_contexts(&mut pol)["pageInfo"]["hasNextPage"] = json!(true);
                reason = "truncated";
            }
            "unknown_check" => {
                policy_first(&mut pol)["status"] = json!("UNRECOGNIZED");
                reason = "unreadable";
            }
            "contradiction" => {
                (patch["mergedAt"], reason) = (json!("2026-10-15T00:00:00Z"), "contradictory")
            }
            "head_changed" | "base_changed" => {
                let k = pick(case == "head_changed", "headRefOid", "baseRefName");
                (after, exp_w, reason) =
                    (Some(json!({ k: "foreign" })), 1, "delivery_evidence_stale");
            }
            "policy_changed" => {
                (next_pol, exp_w) = (Some(pending_policy(&head, "QUEUED", false)), 1)
            }
            "timeout" | "changing_checks_timeout" => {
                (exp_w, reason) = (2, "within 10s");
                if case == "changing_checks_timeout" {
                    let mut n = pending_policy(&head, "QUEUED", true);
                    policy_first(&mut n)["name"] = json!("another required job");
                    next_pol = Some(n);
                }
            }
            "cancelled" => {
                (after, exp_w, reason) =
                    (Some(json!({"error":"execution cancelled"})), 1, "cancelled")
            }
            "owed" | "neutral" | "skipped" | "owed_absent" | "owed_foreign" => {
                f.context.owed_hosted_checks = vec!["CI / clippy".into()];
                pol = pending_policy(&head, "IN_PROGRESS", false);
                if case == "owed_foreign" {
                    patch["statusCheckRollup"] =
                        json!([{"name":"clippy","workflowName":"Foreign","status":"QUEUED"}]);
                    (exp_w, reason) = (2, "within 10s");
                } else if case != "owed_absent" {
                    patch["statusCheckRollup"] = clippy_chk(
                        pick(case == "owed", "QUEUED", "COMPLETED"),
                        pick(case == "neutral", "NEUTRAL", "SKIPPED"),
                    );
                }
                if case == "owed" {
                    (after, exp_w, merges) = (Some(json!({"mergeStateStatus":"CLEAN"})), 1, true);
                    next_pol = Some(pending_policy(&head, "COMPLETED", false));
                }
            }
            _ => unreachable!(),
        }
        f.with_state(|s| {
            s.observations = [Some(patch), after].into_iter().flatten().collect();
            s.policies = [Some(pol), next_pol].into_iter().flatten().collect();
        });
        let (res, waits) = land_poll(&f, 10, 5);
        assert_eq!(waits.len(), exp_w, "{case}: {res:?}");
        f.assert_none(NO_RERUN_OR_UPDATE, case);
        f.assert_sent("ci.commit_jobs", 0, case);
        f.assert_sent("pr.merge", usize::from(merges), case);
        if merges {
            assert_landed(res, case);
            continue;
        }
        let err = res.unwrap_err().to_string();
        assert!(err.contains(reason), "{case}: {err}");
        if case == "cancelled" {
            continue;
        }
        let (raw, ev) = check_pending_refusal(&f, case, &head, reason, &err);
        let (o, req) = (&ev["observation"], &ev["observation"]["required_checks"]);
        match case {
            "empty_contexts" => {
                assert_eq!(o["pr"]["rollup"]["original_count"], 0, "{case}");
                assert_eq!(req["contexts"]["original_count"], 0, "{case}");
                assert_eq!(req["outcome"], "parsed", "{case}");
                assert_eq!(
                    o["classification"]["value"],
                    "blocked: required reviews or checks are not satisfied",
                    "{case}"
                );
            }
            "null_contexts" | "missing_contexts" => {
                assert_eq!(req["outcome"], "parsed", "{case}");
                assert_eq!(req["contexts"]["state"], "missing", "{case}");
                assert_eq!(
                    req["rollup_state"],
                    pick(case == "null_contexts", "null", "missing"),
                    "{case}"
                );
            }
            "timeout" | "changing_checks_timeout" => {
                assert_eq!(req["outcome"], "parsed", "{case}");
                assert_eq!(req["contexts"]["items"][0]["state"], "Pending", "{case}");
                assert_eq!(o["classification"]["value"], "pending", "{case}");
            }
            "review" => {
                assert_eq!(o["pr"]["review"]["value"], "REVIEW_REQUIRED", "{case}");
                assert_eq!(req["state"], "not_collected", "{case}");
            }
            "optional_failed_required_pending" => {
                assert_eq!(o["pr"]["rollup"]["items"][1]["state"], "Failed", "{case}");
                assert_eq!(req["outcome"], "parsed", "{case}");
                assert_eq!(o["classification"]["value"], "pending", "{case}");
                assert_eq!(o["checks"]["state"], "collected", "{case}");
                assert_eq!(o["checks"]["policy"], "branch_rules", "{case}");
                assert_eq!(o["checks"]["review_owed"]["original_count"], 0, "{case}");
                assert_check_categories(
                    &o["checks"],
                    &[("clippy", "Pending")],
                    &[],
                    &[("coverage", "Failed")],
                    case,
                );
            }
            "auth" => assert_eq!(req["outcome"], "read_error", "{case}"),
            "missing_policy" | "truncated" => assert_eq!(req["outcome"], "parse_error", "{case}"),
            "foreign_policy" | "foreign_commit" | "missing_policy_head" => {
                assert_eq!(req["outcome"], "head_mismatch", "{case}")
            }
            "unknown_check" => {
                assert_eq!(req["outcome"], "unreadable_state", "{case}");
                assert_eq!(
                    req["contexts"]["items"][0]["provider_status"]["value"], "UNRECOGNIZED",
                    "{case}"
                );
            }
            "null_rollup" => {
                assert_eq!(o["pr"]["rollup"]["state"], "null", "{case}");
                assert_eq!(req["outcome"], "parsed", "{case}");
                assert_eq!(req["contexts"]["items"][0]["state"], "Pending", "{case}");
                assert_eq!(o["classification"]["value"], "pending", "{case}");
            }
            "unreadable_rollup" => {
                assert_eq!(o["pr"]["rollup"]["state"], "unreadable", "{case}");
                assert_eq!(req["state"], "not_collected", "{case}");
            }
            "bounded_reason" => {
                let r = &ev["reason"];
                let human = r["value"].as_str().unwrap();
                assert!(r["truncated"] == true && r["original_chars"].as_u64().unwrap() > 5000);
                assert!(
                    human.chars().count() == 4096
                        && human.ends_with("landing needs an unambiguous merged state")
                );
                assert!(!raw.contains(&secret), "{case}");
            }
            "bounded_redacted" => {
                assert!(
                    !raw.contains(&secret) && !raw.contains("untrusted-raw-payload-sentinel"),
                    "{case}"
                );
                for e in [&o["pr"]["rollup"], &req["contexts"]] {
                    let n = &e["items"][0]["name"];
                    assert!(
                        e["original_count"] == 40
                            && e["truncated"] == true
                            && e["items"].as_array().unwrap().len() == 32
                    );
                    assert!(
                        n["original_chars"] == 841
                            && n["truncated"] == true
                            && n["value"].as_str().unwrap().chars().count() == 512
                    );
                }
                assert!(raw.len() < 160_000);
            }
            _ => {}
        }
        let reads = match case {
            c if ZERO_READS.split_whitespace().any(|z| z == c) => 0,
            "timeout" | "changing_checks_timeout" | "null_rollup" | "optional" | "owed_foreign" => {
                exp_w
            }
            "head_changed" | "base_changed" | "optional_failed_required_pending" => 1,
            _ => exp_w + 1,
        };
        f.assert_sent("pr.required_checks", reads, case);
    }
}

fn provider_update(remote: &Path, head: &str, shape: UpdateShape) -> String {
    let base_tree = git_rev(remote, "main^{tree}");
    let advanced = commit_tree(remote, &base_tree, &["main"], "the base advances");
    git(remote, &["update-ref", "refs/heads/main", &advanced]);
    let base_side = match shape {
        UpdateShape::Foreign => commit_tree(remote, &base_tree, &[&advanced], "not on main"),
        _ => advanced,
    };
    let tree = match shape {
        UpdateShape::Dirty => git_rev(remote, &format!("{head}^{{tree}}")),
        _ => git(remote, &["merge-tree", "--write-tree", head, &base_side]),
    };
    let parents = pick(
        matches!(shape, UpdateShape::NotAMerge),
        vec![head],
        vec![head, &base_side],
    );
    let merge = commit_tree(remote, &tree, &parents, "Merge branch 'main' into orbit/T1");
    git(remote, &["update-ref", "refs/heads/orbit/T1", &merge]);
    if matches!(shape, UpdateShape::BaseGone) {
        git(remote, &["update-ref", "-d", "refs/heads/main"]);
    }
    merge
}

fn failed(run_id: u64, job_id: u64, log: &'static str) -> FakeJob {
    failed_reading(run_id, job_id, FakeLog::Text(log))
}

fn failed_reading(run_id: u64, job_id: u64, log: FakeLog) -> FakeJob {
    FakeJob {
        run_id,
        job_id,
        conclusion: "failure",
        log,
        run_attempt: 1,
        event: "pull_request",
    }
}

fn passed(run_id: u64, job_id: u64) -> FakeJob {
    FakeJob {
        run_id,
        job_id,
        conclusion: "success",
        log: FakeLog::Text(""),
        run_attempt: 1,
        event: "push",
    }
}

/// ORB-19342: fresh base pass warrants a flake rerun before repair, including spent/shared/transient cases.
fn untouched_failure_reruns_once_after_fresh_base_pass() {
    for case in [
        "pass",
        "repeat",
        "repair_spent",
        "repeat_spent",
        "shared_budget",
        "transient_after_flake",
    ] {
        let spent = matches!(case, "repair_spent" | "repeat_spent");
        let shared = case == "shared_budget";
        let (_sb, mut forge, head, base) = forge_fixture(true, spent);
        if case == "transient_after_flake" {
            forge.ci_retry_policy.max_attempts = 1;
        }
        forge.job(
            &head,
            failed(1, 11, pick(shared, NETWORK_FLAKE, UNTOUCHED_TEST_FAILURE)),
        );
        forge.job(&base, passed(2, 21));
        let (bs, be) = pick(shared, ("14:06", "14:07"), ("14:02", "14:03"));
        set_times(
            &forge,
            &[(11, "14:00", "14:01"), (21, bs, be), (12, "14:04", "14:05")],
        );
        forge.set_after_rerun(match case {
            "pass" | "repair_spent" => passed(1, 12),
            "transient_after_flake" => failed(1, 12, NETWORK_FLAKE),
            _ => failed(1, 12, UNTOUCHED_TEST_FAILURE),
        });
        let outcome = if shared {
            land_with_logical_clock(&forge, 45, 15, |_| {}).0
        } else {
            land_now(&forge)
        };
        forge.assert_sent("ci.rerun_failed", 1, case);
        forge.assert_none(&["pr.update_branch"], case);
        if matches!(case, "pass" | "repair_spent") {
            assert_landed(outcome, case);
            assert_eq!(forge.steps().last(), Some(&Complete));
            assert!(!forge.steps().iter().any(is_stop));
        } else {
            let error = outcome.expect_err(case);
            forge.assert_step(
                pick(
                    matches!(case, "repeat" | "repeat_spent"),
                    StopForRequeue,
                    STOP,
                ),
                case,
            );
            let parts: &[&str] = match case {
                "transient_after_flake" => &[
                    "ci_infrastructure_retry_exhausted",
                    "classification=transient",
                    "attempts=1",
                ],
                "shared_budget" => &[
                    "waiting for a requested CI rerun after 45s",
                    "CI retry was reserved",
                    "observing without resending",
                    "GitHub",
                    "start the failed jobs again",
                    "then retry the landing",
                ],
                _ => &["classified `candidate`", "returns the task to the backlog"],
            };
            forge.assert_reason(case, parts);
            if shared {
                assert_delivery_refused(&error, DeliveryRefusal::CandidateRerunPending, case);
                assert_eq!(
                    evidence_of(&forge)["waiting_gate"],
                    "candidate_rerun_pending",
                    "the reserved rerun must wake from candidate checks"
                );
                assert_eq!(forge.history_count(LANDING_WAITING_FOR_BASE_EVENT), 0);
            }
        }
        let reruns = forge.history_notes("ci_check_rerun");
        assert_eq!(reruns.len(), 1, "{case}: record the rerun once");
        let r = &reruns[0];
        assert!(
            r["head"] == head
                && r["run_id"] == 1
                && r["jobs"][0]["job_id"] == 11
                && r["jobs"][0]["check"] == "CI / clippy",
            "{case}: {r}"
        );
    }
}

/// Only a verified same-PR same-run later-attempt rerun releases a `ci_base_suspect` hold.
fn suspicion_only_history_cannot_admit_repair_from_a_non_pr_run() {
    for (case, run_id, job_id, attempt, event) in [
        ("push_other_run", 3, 31, 1, "push"),
        ("dispatch_other_run", 3, 31, 1, "workflow_dispatch"),
        ("valid_pr_rerun", 1, 12, 2, "pull_request"),
    ] {
        let (_sb, forge, head, base) = forge_fixture(true, false);
        let mut current = failed(run_id, job_id, UNTOUCHED_TEST_FAILURE);
        (current.run_attempt, current.event) = (attempt, event);
        forge.job(&head, current);
        forge.job(&base, passed(2, 21));
        set_times(
            &forge,
            &[(job_id, "14:04", "14:05"), (21, "14:02", "14:03")],
        );
        let note = json!({"head":head,"check":"CI / clippy","signature":"error: shutdown test timed out","run_id":1,"job_id":11,"run_attempt":1,"pr_number":42,"started_at":"2026-10-26T14:00:00Z","completed_at":"2026-10-26T14:01:00Z"});
        forge.push_history(history_row(
            "system",
            "ci_base_suspect",
            Some(note.to_string()),
        ));
        land_now(&forge).expect_err(case);
        forge.assert_none(NO_MERGE_OR_UPDATE, case);
        if case == "valid_pr_rerun" {
            forge.assert_step(StopForRequeue, case);
            forge.assert_reason(case, &["classified `candidate`"]);
            forge.assert_none(&["ci.rerun_failed"], case);
        } else {
            forge.assert_sent("ci.rerun_failed", 0, case);
            forge.assert_step(STOP, case);
        }
    }
}

fn untouched_failure_uses_a_fresh_pass_behind_the_moving_tip() {
    for case in ["fresh_base", "fresh_middle", "stale_middle"] {
        let (_sb, forge, head, base) = forge_fixture(true, false);
        let middle = fix_base(&forge.repo);
        git(
            &forge.repo,
            &["commit", "--allow-empty", "-m", "tip moved again"],
        );
        forge.job(&head, failed(1, 11, UNTOUCHED_TEST_FAILURE));
        forge.job(pick(case == "fresh_base", &base, &middle), passed(2, 21));
        let (bs, be) = pick(
            case == "stale_middle",
            ("12:00", "12:01"),
            ("14:02", "14:03"),
        );
        set_times(&forge, &[(11, "14:00", "14:01"), (21, bs, be)]);
        forge.set_after_rerun(pick(
            case == "stale_middle",
            failed(1, 12, UNTOUCHED_TEST_FAILURE),
            passed(1, 12),
        ));
        let outcome = land_now(&forge);
        forge.assert_sent("ci.rerun_failed", 1, case);
        if case == "stale_middle" {
            assert_contains(
                &outcome.expect_err(case).to_string(),
                &["classified `candidate`"],
                case,
            );
            forge.assert_step(StopForRequeue, case);
        } else {
            assert_landed(outcome, case);
        }
        forge.assert_none(&["pr.update_branch"], case);
    }
}

#[cfg(unix)]
fn untouched_failure_checks_push_history_through_the_real_adapter() {
    const GH: &str = "#!/bin/sh\nset -eu\ncase \"$*\" in\n *'/actions/runs/2/jobs'*) cat ci-jobs.json ;;\n *'/actions/runs') exit 1 ;;\n *'/actions/runs '*)\n  case \"$*\" in\n   *head_sha=*) printf '%s' '{\"total_count\":0,\"workflow_runs\":[]}' ;;\n   *event=push*branch=main*) cat ci-runs.json ;;\n   *) exit 1 ;;\n  esac ;;\n *) exit 1 ;;\nesac\n";
    const CASES: &str = "fresh stale_job stale_run pull_request other_branch foreign_commit \
        pending cancelled wrong_job";
    for case in CASES.split_whitespace() {
        let (_sb, forge, head, base) = forge_fixture(true, false);
        let middle = fix_base(&forge.repo);
        git(
            &forge.repo,
            &["commit", "--allow-empty", "-m", "tip moved again"],
        );
        let tip = git_rev(&forge.repo, "main");
        forge.job(&head, failed(1, 11, UNTOUCHED_TEST_FAILURE));
        forge.job(&base, passed(9, 91));
        forge.with_state(|s| {
            s.base_push_provider = true;
            s.job_times.insert(11, (at("14:00"), at("14:01")));
            s.after_rerun = Some(passed(1, 12));
        });
        let runs = json!({"total_count":200,"workflow_runs":[
            {"id":2,"workflow_id":1,"name":"CI","event":pick(case=="pull_request","pull_request","push"),"head_branch":pick(case=="other_branch","other","main"),"head_sha":pick(case=="foreign_commit",&head,&middle),"status":pick(case=="pending","in_progress","completed"),"conclusion":pick(case=="cancelled","cancelled","success"),"run_started_at":pick(case=="stale_run","2026-10-26T12:00:00Z","2026-10-26T14:02:00Z")},
            {"id":3,"workflow_id":1,"name":"CI","event":"push","head_branch":"main","head_sha":tip,"status":"in_progress","conclusion":null,"run_started_at":"2026-10-26T14:04:00Z"}
        ]});
        let jobs = json!({"total_count":1,"jobs":[{"id":21,"name":pick(case=="wrong_job","other","clippy"),"status":"completed","conclusion":"success","started_at":pick(case=="stale_job","2026-10-26T12:00:00Z","2026-10-26T14:02:00Z"),"completed_at":"2026-10-26T14:03:00Z","steps":[]}]});
        fs::write(forge.repo.join("ci-runs.json"), runs.to_string()).unwrap();
        fs::write(forge.repo.join("ci-jobs.json"), jobs.to_string()).unwrap();
        let _env = install_fake_gh(&forge.repo, GH);
        let outcome = land_now(&forge);
        if matches!(case, "fresh" | "stale_job" | "stale_run") {
            assert_landed(outcome, case);
            forge.assert_sent("ci.rerun_failed", 1, case);
        } else {
            assert!(
                outcome.as_ref().is_err_and(is_base_pending),
                "{case}: {outcome:?}"
            );
            forge.assert_none(&["ci.rerun_failed", "pr.merge"], case);
        }
        forge.assert_none(&["pr.update_branch"], case);
    }
}

/// [ORB-15956] An inherited failure updates the branch onto the fixed base and lands.
fn a_check_failure_inherited_from_the_base_updates_the_branch_and_lands() {
    let (_sb, forge, cand, base) = forge_fixture(true, false);
    let fixed = fix_base(&forge.repo);
    inherited_jobs(&forge, &cand, &base, &fixed, passed(3, 31));
    forge.set_after_update(passed(4, 41));
    assert_landed(land_now(&forge), "the update lands");
    forge.assert_sent("pr.update_branch", 1, "inherited");
    forge.assert_none(&["ci.rerun_failed"], "inherited");
    assert_eq!(ledger_classes(&forge), [CiFailureClass::Infrastructure]);
    let head = head_of(&forge);
    assert_eq!(
        git(
            &forge.repo,
            &["rev-parse", &format!("{head}^1"), &format!("{head}^2")]
        ),
        format!("{cand}\n{fixed}"),
        "merged head has candidate + fixed base"
    );
    assert_eq!(
        forge.sent("pr.merge")[0]["reviewed_head_sha"],
        head.as_str()
    );
    let steps = forge.steps();
    assert!(
        steps.last() == Some(&Complete) && !steps.iter().any(is_stop),
        "{steps:?}"
    );
    assert!(
        forge
            .updates
            .lock()
            .unwrap()
            .iter()
            .filter_map(|u| u.observed.as_ref())
            .all(|o| o.candidate.commit == cand),
        "owner observes validated candidate"
    );
    let ev = evidence_of(&forge);
    assert_eq!(ev["updated_head"], head.as_str(), "{ev}");
    assert_contains(
        ev["check_recovery"][0].as_str().unwrap(),
        &["inherited", &fixed],
        "check_recovery",
    );
}

/// An approved held pull request never reserves a base update or updates its
/// branch on an inherited check failure against an advanced base tip.
fn an_approved_held_pull_request_stops_on_an_inherited_failure_without_updating() {
    use orbit_types::workflow::{CompletionHold, CompletionHoldField};

    let (_sb, mut forge, cand, base) = forge_fixture(true, false);
    let fixed = fix_base(&forge.repo);
    inherited_jobs(&forge, &cand, &base, &fixed, passed(3, 31));
    forge.set_after_update(passed(4, 41));
    forge.context.approved_hold = Some(CompletionHold {
        rule: "sensitive".into(),
        field: CompletionHoldField::Tags,
        pattern: "security".into(),
        matched: "security".into(),
        matched_task_id: None,
        run_id: "previous".into(),
    });
    assert!(land_now(&forge).is_err(), "approved hold must stop");
    forge.assert_none(NO_RERUN_UPDATE_OR_MERGE, "approved hold inherited failure");
    assert_eq!(
        forge.history_count(PR_BASE_UPDATE_RESERVED_EVENT),
        0,
        "approved hold must not reserve a base update"
    );
    assert_eq!(head_of(&forge), cand, "approved head remains unchanged");
    forge.assert_step(STOP, "approved hold stops cleanly");
    forge.assert_reason(
        "approved hold inherited failure",
        &["inherited", "approved hold", "never updates"],
    );
}

fn inherited_landing_waits_for_a_later_passing_base_and_updates_again() {
    let (_sb, forge, cand, base) = forge_fixture(true, false);
    let forge = Rc::new(forge);
    let red_tip = fix_base(&forge.repo);
    inherited_jobs(
        &forge,
        &cand,
        &base,
        &red_tip,
        failed(3, 31, CLIPPY_DEAD_CODE),
    );
    forge.set_after_update(failed(4, 41, CLIPPY_DEAD_CODE));
    let (waits, cap_forge) = (Rc::new(Cell::new(0)), forge.clone());
    let cap_waits = waits.clone();
    let res = with_vcs_retry_wait(
        move |_| {
            cap_waits.set(cap_waits.get() + 1);
            if cap_waits.get() == 1 {
                let tree = git_rev(&cap_forge.repo, "main^{tree}");
                let fixed = commit_tree(&cap_forge.repo, &tree, &["main"], "the base recovers");
                git(&cap_forge.repo, &["update-ref", "refs/heads/main", &fixed]);
                cap_forge.job(&fixed, passed(5, 51));
                cap_forge.set_after_update(passed(6, 61));
            }
        },
        || {
            land_with(
                forge.as_ref(),
                json!({"max_wait_seconds": 30, "poll_interval_seconds": 5}),
            )
        },
    );
    assert_landed(res, "the later base fix resumes landing");
    assert_eq!(waits.get(), 1);
    forge.assert_sent("pr.update_branch", 2, "later recovery");
    assert!(forge.history_count(LANDING_WAITING_FOR_BASE_EVENT) > 0);
    assert_eq!(forge.history_count("pr_base_update_reserved"), 2);
}

fn landing_accepts_two_clean_operator_base_merges_and_refuses_a_dirty_hop() {
    use UpdateShape::{CleanMerge, Dirty, Foreign, NotAMerge};
    for shape in [CleanMerge, Dirty, NotAMerge, Foreign] {
        let (remote, _sb, forge, cand, _) = published_forge(false, true);
        let first = provider_update(remote.path(), &cand, shape);
        let second = provider_update(remote.path(), &first, CleanMerge);
        forge.with_state(|s| s.head = second.clone());
        forge.job(&second, passed(1, 11));
        let res = land_now(&forge);
        if matches!(shape, CleanMerge) {
            assert_landed(res, "both clean hops are the accepted candidate");
            assert_eq!(forge.sent("pr.merge")[0]["reviewed_head_sha"], second);
        } else {
            res.expect_err("a clean outer merge cannot hide an invalid inner hop");
            forge.assert_none(&["pr.merge"], "invalid inner hop");
        }
    }
}

/// [ORB-16322] [ORB-16890] Surviving inherited failures repair once, requeue if spent, or hold on red tip.
fn an_inherited_failure_that_survives_the_branch_update_gets_one_repair() {
    let run = |label: &str, spent: bool, tip_ok: bool, after: &'static str| {
        let rep = tip_ok && !spent;
        let sig = pick(
            after == CANDIDATE_ERROR,
            "cannot find value `delivered` in this scope",
            "function `stale_helper` is never used",
        );
        let (_sb, forge, cand, base) = forge_fixture(true, spent);
        let fixed = fix_base(&forge.repo);
        inherited_jobs(
            &forge,
            &cand,
            &base,
            &fixed,
            pick(tip_ok, passed(3, 31), failed(3, 31, CLIPPY_DEAD_CODE)),
        );
        forge.set_after_update(failed(4, 41, after));
        let err = land_now(&forge).expect_err("the surviving failure stops the landing");
        if spent && tip_ok {
            assert_candidate_requeue_held(&err, &forge, &cand, label);
        } else if tip_ok {
            assert!(
                !matches!(&err, OrbitError::DeliveryRefused { .. }),
                "{label}: {err}"
            );
        }
        forge.assert_sent("pr.update_branch", 1, label);
        forge.assert_none(&["ci.rerun_failed", "pr.merge"], label);
        forge.assert_step(
            pick(spent && tip_ok, StopForRequeue, Stop { repairable: rep }),
            label,
        );
        let r = forge.stop_reason();
        assert_contains(
            &r,
            &["CI / clippy", sig, "Process completed with exit code 101"],
            label,
        );
        if rep {
            assert!(
                r.contains("automatic repair") && !r.contains("stays in review"),
                "{label}: {r}"
            );
        } else if spent {
            assert_contains(
                &r,
                &[
                    "automatic repair is already spent",
                    "returns the task to the backlog",
                ],
                label,
            );
        } else {
            assert!(
                r.contains("base never recovered")
                    && r.contains("stays in review")
                    && !r.contains("automatic repair"),
                "{label}: {r}"
            );
        }
        assert!(err.to_string().contains(sig), "{label}: {err}");
    };
    run(
        "candidate diagnostic on a green tip",
        false,
        true,
        CANDIDATE_ERROR,
    );
    run("repair already spent", true, true, CANDIDATE_ERROR);
    run(
        "the base diagnostic survives onto a green tip",
        false,
        true,
        CLIPPY_DEAD_CODE,
    );
    run("the tip is red too", false, false, CLIPPY_DEAD_CODE);
}

/// [ORB-23953] [model ranking §5.1] Candidate-caused failures rerun once when citing no changed file, then requeue held.
fn a_candidate_caused_check_failure_requeues_the_candidate() {
    for (spent, base_ran) in [(false, true), (true, true), (false, false)] {
        let (_sb, forge, cand, base) = forge_fixture(false, spent);
        forge.job(&cand, failed(1, 11, CANDIDATE_ERROR));
        forge.set_after_rerun(failed(1, 12, CANDIDATE_ERROR));
        if base_ran {
            forge.job(&base, passed(2, 21));
        }
        let err = land_now(&forge).expect_err("the candidate's failure stops the landing");
        assert_candidate_requeue_held(&err, &forge, &cand, "candidate-caused");
        forge.assert_step(StopForRequeue, "candidate-caused");
        forge.assert_reason(
            "candidate-caused",
            &[
                "classified `candidate`",
                "cannot find value `delivered` in this scope",
                "Process completed with exit code 101",
            ],
        );
        assert!(err.to_string().contains("classified `candidate`"), "{err}");
        forge.assert_none(NO_MERGE_OR_UPDATE, "candidate failure");
        forge.assert_sent("ci.rerun_failed", 1, "candidate failure");
        let ledger = ci_failure_ledger(&forge.history.lock().unwrap());
        let [e] = ledger.as_slice() else {
            panic!("one recorded failure, got {ledger:?}");
        };
        assert!(
            e.record.class == CiFailureClass::Unknown
                && e.class == CiFailureClass::Code
                && e.record.head_sha == cand
                && e.changes.len() == 1,
            "{e:?}"
        );
    }
}

fn untouched_failure_requires_the_same_signature_unchanged_head_rerun() {
    const UNTOUCHED: &str = "error[vulnerability]: allocator shim corrupts memory\n    ┌─ /home/runner/work/repo/repo/README.md:365:1\n";
    const CHANGED: &str = "error[vulnerability]: allocator shim corrupts memory\n    ┌─ /home/runner/work/repo/repo/work.txt:365:1\n";
    const UNCHANGED_GH: &str = "error[workflow]: invalid action pin\n    ┌─ /home/runner/work/repo/repo/.github/workflows/ci.yml:12:1\n";
    for case in "stale changed fresh_green fresh_red github_stale github_changed stale_pass"
        .split_whitespace()
    {
        let (_sb, mut forge, orig, base) = forge_fixture(false, false);
        let cand = if case == "github_changed" {
            change_candidate_workflow(&mut forge)
        } else {
            orig
        };
        let forge = Arc::new(forge);
        let log = match case {
            "changed" => CHANGED,
            "github_stale" | "github_changed" => UNCHANGED_GH,
            _ => UNTOUCHED,
        };
        let reruns = matches!(case, "fresh_green" | "stale" | "github_stale");
        forge.job(&cand, failed(1, 11, log));
        forge.job(
            &base,
            pick(
                case == "fresh_red",
                failed(2, 21, CLIPPY_DEAD_CODE),
                passed(2, 21),
            ),
        );
        if reruns {
            forge.set_after_rerun(failed(
                1,
                12,
                pick(case == "github_stale", UNCHANGED_GH, UNTOUCHED),
            ));
        } else if case == "stale_pass" {
            forge.set_after_rerun(passed(1, 12));
        }
        set_times(&forge, &[(11, "14:00", "14:01"), (21, "12:00", "12:01")]);
        let (cap, ref_base) = (forge.clone(), base.clone());
        let outcome = with_vcs_retry_wait(
            move |_| {
                if case.starts_with("fresh_") {
                    cap.with_state(|s| {
                        s.jobs.insert(
                            ref_base.clone(),
                            pick(
                                case == "fresh_green",
                                passed(3, 31),
                                failed(3, 31, UNTOUCHED),
                            ),
                        );
                        s.job_times.insert(31, (at("14:02"), at("14:03")));
                    });
                }
            },
            || {
                land_with(
                    forge.as_ref(),
                    json!({"max_wait_seconds": 60, "poll_interval_seconds": 30}),
                )
            },
        );
        if case == "stale_pass" {
            assert_landed(outcome, "a passing same-head rerun clears the failure");
            forge.assert_sent("ci.rerun_failed", 1, case);
            assert_eq!(ledger_classes(&forge), [CiFailureClass::Flaky], "{case}");
            continue;
        }
        let err = outcome.expect_err(case);
        if case == "fresh_red" {
            assert!(is_base_pending(&err), "{case}: no job recovery: {err}");
        }
        let changed = matches!(case, "changed" | "github_changed");
        forge.assert_step(pick(reruns || changed, StopForRequeue, STOP), case);
        forge.assert_none(NO_MERGE_OR_UPDATE, case);
        forge.assert_sent("ci.rerun_failed", usize::from(reruns), case);
        if changed {
            forge.assert_reason(case, &["classified `candidate`"]);
        } else if reruns {
            forge.assert_reason(case, &["classified `candidate`"]);
            assert_eq!(
                forge.history_count("ci_base_suspect"),
                0,
                "{case}: no suspect hold"
            );
        } else {
            assert_eq!(
                forge.history_count("ci_base_suspect"),
                1,
                "{case}: suspect once"
            );
            assert!(
                forge
                    .sent("ci.commit_jobs")
                    .iter()
                    .filter(|i| i["commit"] == base)
                    .count()
                    >= 2,
                "{case}"
            );
            assert_eq!(case, "fresh_red");
            forge.assert_reason(case, &["classified `inherited`"]);
        }
    }
}

fn untouched_failure_escalates_after_configured_base_ci_cycles() {
    let (_sb, forge, cand, base) = forge_fixture(false, false);
    forge.job(&cand, failed(1, 11, UNTOUCHED_TEST_FAILURE));

    let err = land_cycles(&forge, 2).expect_err("the unresolved base evidence is held");
    let esc = "escalated after 2 base CI observation cycles";
    assert!(
        is_base_pending(&err) && err.to_string().contains(esc),
        "held: {err}"
    );
    assert_eq!(evidence_of(&forge)["waiting_gate"], "base_checks_pending");
    let parts = ["CI / clippy", "shutdown test timed out", "agent-main"];
    forge.assert_reason("base cycle limit", &parts);
    forge.assert_step(STOP, "base cycle limit");
    let cj = forge.sent("ci.commit_jobs");
    let obs = cj
        .iter()
        .filter(|i| i["commit"] == base && i["latest_push_branch"] == "main")
        .count();
    assert_eq!(
        obs, 3,
        "one observation per cycle plus final base proof (ORB-25926)"
    );
    forge.assert_none(NO_RERUN_UPDATE_OR_MERGE, "base cycle limit");
}

/// ORB-25809 / ORB-25871: a proven green base at end of observation reclassifies base-suspect to candidate requeue.
fn base_suspect_failure_on_a_proven_green_base_requeues_the_candidate() {
    for case in ["proven green", "no base pass", "red tip"] {
        let (_sb, forge, cand, base) = forge_fixture(false, false);
        let mut head_job = failed(1, 11, UNTOUCHED_TEST_FAILURE);
        head_job.event = "push";
        forge.job(&cand, head_job);
        if case != "no base pass" {
            forge.job(&base, passed(2, 21));
        }
        if case == "red tip" {
            let tip = fix_base(&forge.repo);
            forge.job(&tip, failed(3, 31, UNTOUCHED_TEST_FAILURE));
        }
        let ts = [
            (11, "14:00", "14:01"),
            (21, "13:00", "13:01"),
            (31, "13:30", "13:31"),
        ];
        set_times(&forge, &ts);

        let err = land_cycles(&forge, 2).expect_err(case);
        forge.assert_none(NO_RERUN_UPDATE_OR_MERGE, case);
        let hist = forge.history.lock().unwrap();
        let reclass: Vec<_> = hist
            .iter()
            .filter(|r| r.event == CI_BASE_SUSPECT_RECLASSIFIED_EVENT)
            .filter_map(|r| CiBaseSuspectReclassification::from_history_note(r.note.as_deref()))
            .collect();
        drop(hist);
        if case == "proven green" {
            assert_candidate_requeue_held(&err, &forge, &cand, case);
            forge.assert_step(StopForRequeue, case);
            let p = ["classified `candidate`", "base-suspect observation ended"];
            forge.assert_reason(case, &p);
            let [r] = reclass.as_slice() else {
                panic!("{case}: got {reclass:?}");
            };
            assert_eq!(r.base_run_id, Some(2));
            assert_eq!(
                (r.base_sha.as_str(), r.check.as_str()),
                (base.as_str(), "CI / clippy")
            );
            assert_eq!(
                (r.head.as_str(), r.from.as_str(), r.to.as_str()),
                (cand.as_str(), "base-suspect", "candidate")
            );
        } else {
            let esc = "escalated after 2 base CI observation cycles";
            assert!(
                is_base_pending(&err) && err.to_string().contains(esc),
                "{case}: {err}"
            );
            forge.assert_step(STOP, case);
            assert!(
                reclass.is_empty(),
                "{case}: nothing is reclassified: {reclass:?}"
            );
        }
    }
}

fn untouched_failure_on_a_moved_tip_follows_the_fresh_base_check() {
    const UNTOUCHED: &str = "error[vulnerability]: allocator shim corrupts memory\n    ┌─ /home/runner/work/repo/repo/README.md:365:1\n";
    for (case, tip_ok) in [("fresh pass", true), ("fresh same failure", false)] {
        let (_sb, forge, cand, base) = forge_fixture(false, false);
        let fixed = fix_base(&forge.repo);
        forge.job(&cand, failed(1, 11, UNTOUCHED));
        forge.job(&base, passed(2, 21));
        forge.job(
            &fixed,
            pick(tip_ok, passed(3, 31), failed(3, 31, UNTOUCHED)),
        );
        if tip_ok {
            forge.set_after_rerun(failed(1, 12, UNTOUCHED));
        } else {
            forge.set_after_update(failed(4, 41, UNTOUCHED));
        }
        set_times(
            &forge,
            &[
                (11, "14:00", "14:01"),
                (21, "12:00", "12:01"),
                (31, "14:02", "14:03"),
                (41, "14:04", "14:05"),
            ],
        );

        let err = land_now(&forge).expect_err(case);

        assert!(err.to_string().contains("allocator shim"), "{case}: {err}");
        forge.assert_none(&["pr.merge"], case);
        forge.assert_sent("ci.rerun_failed", usize::from(tip_ok), case);
        if tip_ok {
            forge.assert_none(&["pr.update_branch"], case);
            forge.assert_step(StopForRequeue, case);
            forge.assert_reason(case, &["classified `candidate`"]);
            assert_eq!(
                forge.history_count("ci_base_suspect"),
                0,
                "{case}: not base-suspect"
            );
        } else {
            forge.assert_sent("pr.update_branch", 1, case);
            forge.assert_step(STOP, case);
            let parts = [
                "classified `inherited`",
                "base never recovered",
                "stays in review",
            ];
            forge.assert_reason(case, &parts);
        }
    }
}

/// ORB-21586: untouched failure with passing base repairs/requeues when its retry stays unreadable.
fn untouched_failure_with_a_passing_base_repairs_when_its_retry_is_unreadable() {
    for (case, spent) in [("repair available", false), ("repair spent", true)] {
        let (_sb, forge, cand, base) = forge_fixture(false, spent);
        forge.job(&cand, failed(1, 11, UNTOUCHED_TEST_FAILURE));
        forge.job(&base, passed(2, 21));
        forge.with_state(|s| s.rerun_plan_error = Some(RETRY_UNREADABLE));
        set_times(&forge, &[(11, "14:00", "14:01"), (21, "12:00", "12:01")]);

        let (outcome, polls) = land_counting_polls(&forge);
        let err = outcome.expect_err(case);
        assert!(
            !is_base_pending(&err),
            "{case}: must not wait out deadline: {err}"
        );
        assert_eq!(polls, 2, "{case}: escalate on the third observation cycle");
        forge.assert_sent("ci.rerun_plan", 3, case);
        forge.assert_none(NO_RERUN_UPDATE_OR_MERGE, case);
        forge.assert_step(pick(spent, StopForRequeue, Stop { repairable: true }), case);
        let parts = [
            "classified `flaky`",
            "the failure is the candidate's own",
            "retry requires a completed failed attempt",
        ];
        forge.assert_reason(case, &parts);
    }
}

/// ORB-21586: unreadable retry evidence without a base pass stops in review naming the read failure.
fn unreadable_retry_evidence_stops_the_landing_naming_the_read_failure() {
    let (_sb, forge, cand, _) = forge_fixture(false, false);
    forge.job(&cand, failed(1, 11, NETWORK_FLAKE));
    forge.with_state(|s| s.rerun_plan_error = Some(RETRY_UNREADABLE));

    let (outcome, polls) = land_counting_polls(&forge);
    let err = outcome.expect_err("unreadable retry evidence stops the landing");
    assert!(!is_base_pending(&err), "must not wait out deadline: {err}");
    assert_eq!(polls, 2, "stop on the third observation cycle");
    forge.assert_step(STOP, "unreadable retry");
    let parts = [
        "could not be read after 3 observation cycles",
        "retry requires a completed failed attempt",
    ];
    forge.assert_reason("unreadable retry", &parts);
    assert!(!forge.stop_reason().contains("waiting for"));
    forge.assert_none(NO_RERUN_UPDATE_OR_MERGE, "unreadable retry");
}

fn assert_candidate_requeue_held(error: &OrbitError, forge: &FakeForge, cand: &str, case: &str) {
    let OrbitError::DeliveryRefused {
        refusal, message, ..
    } = error
    else {
        panic!("{case}: a candidate requeue holds the landing instead of failing: {error}");
    };
    assert_eq!(
        *refusal,
        DeliveryRefusal::LandingRepairRequeue,
        "{case}: {message}"
    );
    assert_eq!(refusal.error_code(), "delivery_landing_repair_requeue");
    let rec = match HeldFailure::of(Some(refusal.error_code()), Some(message)) {
        Some(HeldFailure::DeliveryRefused(actual)) => {
            assert_eq!(actual, DeliveryRefusal::LandingRepairRequeue, "{case}");
            JobRunState::Held
        }
        other => panic!("{case}: expected held outcome, got {other:?}"),
    };
    assert_eq!(rec.to_string(), "held", "{case}");
    assert_ne!(rec, JobRunState::Failed, "{case}");
    assert_ne!(rec, JobRunState::Interrupted, "{case}");
    let orbit_types::workflow::handoff::LandingStopEvidence::OwnerRefusal(ev) =
        orbit_types::workflow::handoff::LandingStopEvidence::parse(&forge.last_evidence())
    else {
        panic!("{case}: requeue evidence is the owner landing refusal");
    };
    assert_eq!(ev.requeue, Some(true), "{case}: {ev:?}");
    let phrase = "returns the task to the backlog";
    assert!(
        ev.reason.value.contains(phrase),
        "{case}: {}",
        ev.reason.value
    );
    assert_eq!(
        ev.accepted["candidate"]["value"].as_str(),
        Some(cand),
        "{case}: {}",
        ev.accepted
    );
    assert!(
        message.contains("handoff_land:") && error.to_string().contains(phrase),
        "{case}: {error}"
    );
}

fn an_unreadable_log_and_a_spent_transient_rerun_hold_the_landing() {
    let (_sb, forge, cand, _) = forge_fixture(false, false);
    forge.job(&cand, failed_reading(1, 11, FakeLog::Unreadable));
    let err = land_now(&forge).expect_err("an unreadable log stays resumable in review");
    assert_refused_has(
        &err,
        DeliveryRefusal::ForgeObservationUnavailable,
        &[
            "the failure was not classified",
            "the log of 'CI / clippy' could not be read",
        ],
        "unreadable log",
    );
    forge.assert_step(STOP, "unreadable log");
    forge.assert_none(NO_RERUN_UPDATE_OR_MERGE, "unreadable log");

    let (_sb, mut forge, cand, _) = forge_fixture(false, false);
    forge.context.owed_hosted_checks = vec!["Extra / optional".into()];
    forge.job(&cand, failed(1, 11, NETWORK_FLAKE));
    forge.with_state(|s| s.extra_unanswered_check = true);
    let err = land_now(&forge).expect_err("a spent transient rerun stays in review");
    assert_refused_has(
        &err,
        DeliveryRefusal::CheckEvidenceInconclusive,
        &[
            "classified `transient`",
            "it failed again after its one rerun, so the candidate stays in review",
        ],
        "spent transient",
    );
    forge.assert_step(STOP, "spent transient");
    forge.assert_none(NO_RERUN_UPDATE_OR_MERGE, "spent transient");
}

fn a_transient_check_failure_respects_the_configured_retry_limit() {
    for (rerun, lands) in [(passed(1, 12), true), (failed(1, 12, NETWORK_FLAKE), false)] {
        let (_sb, mut forge, cand, _) = forge_fixture(true, false);
        forge.ci_retry_policy.max_attempts = 1;
        forge.job(&cand, failed(1, 11, NETWORK_FLAKE));
        forge.set_after_rerun(rerun);

        let outcome = land_now(&forge);
        let sent = forge.sent("ci.rerun_failed");
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0]["run_id"], "1");
        assert_eq!(sent[0]["plan"]["head_sha"], cand);
        assert_eq!(sent[0]["plan"]["failed_jobs"][0]["id"], 11);
        forge.assert_none(&["pr.update_branch"], "transient");
        assert_eq!(ledger_classes(&forge), [CiFailureClass::Infrastructure]);
        if lands {
            assert_landed(outcome, "the rerun passes");
        } else {
            let err = outcome.expect_err("a second transient failure stops");
            assert!(
                !matches!(&err, OrbitError::DeliveryRefused { .. }),
                "transient: {err}"
            );
            forge.assert_step(STOP, "transient");
            let parts = [
                "ci_infrastructure_retry_exhausted",
                "classification=transient",
                "attempts=1",
                "limit=1",
            ];
            forge.assert_reason("transient", &parts);
            let holds = forge.history_notes("ci_infrastructure_retry_exhausted");
            assert_eq!(holds.len(), 1);
            assert_eq!(holds[0]["classification"], "transient");
            assert_eq!(holds[0]["attempts"], 1);
        }
    }
}

#[cfg(unix)]
fn transient_non_pull_request_rerun_is_refused_without_retrying() {
    const GH: &str = concat!(
        "#!/bin/sh\nset -eu\ncase \"$*\" in\n",
        " *'graphql'*) cat gh-policy.json ;;\n",
        " *'pulls/42'*) cat gh-pr.json ;;\n",
        " *'rules/branches/'*) cat gh-rules.json ;;\n",
        " *'/protection'*) echo 'gh: Branch not protected (HTTP 404)' >&2; exit 1 ;;\n",
        " *'check-runs'*) cat gh-checks.json ;;\n",
        " *'/status'*) cat gh-statuses.json ;;\n",
        " *'/actions/runs?'*) cat gh-runs.json ;;\n",
        " *'/actions/runs/1'*) cat gh-run.json ;;\n",
        " *'repos/{owner}/{repo}') cat gh-repo.json ;;\n",
        " *) exit 1 ;;\nesac\n",
    );
    for event in ["push", "workflow_dispatch"] {
        let (_sb, forge, cand, base) = forge_fixture(true, false);
        let mut failure = failed(1, 11, NETWORK_FLAKE);
        failure.event = event;
        forge.job(&cand, failure);
        forge.with_state(|s| s.real_rerun_plan = true);

        let rj = json!({"id":1,"full_name":"owner/repository","url":"https://api.github.com/repos/owner/repository"});
        let w = |n: &str, v: Value| fs::write(forge.repo.join(n), v.to_string()).unwrap();
        w("gh-repo.json", rj.clone());
        w(
            "gh-pr.json",
            json!({"number":42,"state":"open","merged":false,"head":{"sha":cand,"ref":"orbit/T1","repo":rj},"base":{"sha":base,"ref":"main","repo":rj}}),
        );
        w(
            "gh-policy.json",
            json!({"data":{"repository":{"pullRequest":{"headRefOid":cand,"baseRefName":"main","reviewDecision":null,"baseRef":{"branchProtectionRule":{"requiredStatusChecks":[{"context":"clippy","app":{"databaseId":15368}}]}}}}}}),
        );
        w("gh-rules.json", json!([]));
        w(
            "gh-checks.json",
            json!({"total_count":1,"check_runs":[{"id":100,"head_sha":cand,"name":"clippy","app":{"id":15368,"slug":"github-actions"},"status":"completed","conclusion":"failure","check_suite":{"id":10}}]}),
        );
        w(
            "gh-statuses.json",
            json!({"sha":cand,"repository":rj,"total_count":0,"statuses":[]}),
        );
        w(
            "gh-runs.json",
            json!({"total_count":1,"workflow_runs":[{"id":1,"workflow_id":1,"run_attempt":1}]}),
        );
        w(
            "gh-run.json",
            json!({"id":1,"workflow_id":1,"run_attempt":1,"repository":{"id":1},"head_repository":{"id":1},"head_sha":cand,"head_branch":"orbit/T1","event":event}),
        );
        let _env = install_fake_gh(&forge.repo, GH);

        let err = land_with(
            &forge,
            json!({"max_wait_seconds": 0, "max_base_ci_cycles": 1}),
        )
        .expect_err("refused");
        assert!(err.to_string().contains("workflow event"), "{event}: {err}");
        forge.assert_step(STOP, event);
        forge.assert_reason(
            event,
            &["workflow event", "nothing is rerun, updated or repaired"],
        );
        forge.assert_none(NO_RERUN_UPDATE_OR_MERGE, event);
        assert_eq!(
            forge.history_count("ci_check_rerun"),
            0,
            "{event}: no rerun recorded"
        );
    }
}

/// [ORB-15970] Unreadable jobs/logs or diagnostic-free logs stop in review and spend nothing.
fn a_check_failure_whose_evidence_cannot_be_read_spends_nothing() {
    use FakeLog::{Text, Unreadable, Unrecovered};
    let run = |case: &str, h_log: FakeLog, b_log: Option<FakeLog>, unrd: u8, why: &str| {
        let (_sb, forge, cand, base) = forge_fixture(true, false);
        let fixed = fix_base(&forge.repo);
        forge.job(&cand, failed_reading(1, 11, h_log));
        let bj = b_log.map_or_else(|| passed(2, 21), |l| failed_reading(2, 21, l));
        forge.job(&base, bj);
        forge.job(&fixed, passed(3, 31));
        forge.with_state(|s| {
            if unrd == 1 {
                s.unreadable.push(base);
            } else if unrd == 2 {
                s.unreadable.push(fixed);
            }
        });
        land_now(&forge).expect_err("unreadable evidence stops the landing");
        forge.assert_step(STOP, case);
        forge.assert_reason(case, &[why, "stays in review"]);
        forge.assert_none(NO_RERUN_UPDATE_OR_MERGE, case);
        assert_eq!(ledger_classes(&forge), [CiFailureClass::Unknown], "{case}");
    };
    let (dc, ce, em) = (Text(CLIPPY_DEAD_CODE), Text(CANDIDATE_ERROR), Text(""));
    run("base jobs unreadable", dc, Some(dc), 1, "the jobs on base");
    run(
        "current base jobs unreadable",
        ce,
        None,
        2,
        "the jobs on the current base",
    );
    run("base log unreadable", dc, Some(Unreadable), 0, "HTTP 502");
    run(
        "base log recovered no text",
        dc,
        Some(Unrecovered),
        0,
        "recovered no text",
    );
    run(
        "head log recovered no text",
        Unrecovered,
        Some(em),
        0,
        "recovered no text",
    );
    run("step names only", em, Some(em), 0, "names no diagnostic");
}

/// [ORB-15970] A branch update is verified against the freshly fetched landing base it merged.
fn a_branch_update_is_verified_against_the_base_it_merged() {
    use UpdateShape::{BaseGone, CleanMerge, Dirty, Foreign, NotAMerge};
    for shape in [CleanMerge, Foreign, Dirty, NotAMerge, BaseGone] {
        let lands = matches!(shape, CleanMerge);
        let (_remote, _sb, forge, cand, base) = published_forge(true, true);
        let fixed = git_rev(&forge.repo, "main");
        inherited_jobs(&forge, &cand, &base, &fixed, passed(3, 31));
        forge.with_state(|s| {
            s.after_update = Some(passed(4, 41));
            s.update = shape;
        });

        let outcome = land_now(&forge);
        forge.assert_sent("pr.update_branch", 1, "update");
        let head = head_of(&forge);
        if lands {
            assert_landed(outcome, &format!("{shape:?}"));
            assert_eq!(
                forge.sent("pr.merge")[0]["reviewed_head_sha"],
                head.as_str()
            );
        } else {
            outcome.expect_err("an unverified head stops the landing");
            forge.assert_step(STOP, "unverified");
            forge.assert_none(&["pr.merge"], "unverified");
        }
    }
}

/// [ORB-15976] A cached branch update cannot land if the initial fetch fails; restoring origin lands it.
fn a_cached_branch_update_requires_a_fresh_landing_base() {
    let (remote, _sb, forge, cand, _) = published_forge(true, false);
    let head = provider_update(remote.path(), &cand, UpdateShape::CleanMerge);
    git(&forge.repo, &["fetch", "-q", "origin"]);
    let base = git_rev(&forge.repo, "origin/main");
    let parents = git(&forge.repo, &["rev-list", "--parents", "-n", "1", &head]);
    assert_eq!(
        parents,
        format!("{head} {cand} {base}"),
        "cached before fetch fails"
    );
    forge.with_state(|s| s.head = head.clone());
    forge.job(&head, passed(1, 11));
    let bad = remote
        .path()
        .join("unreachable.git")
        .to_string_lossy()
        .into_owned();
    git(&forge.repo, &["remote", "set-url", "origin", &bad]);

    land_now(&forge).expect_err("a cached branch update cannot land after the initial fetch fails");

    forge.assert_step(STOP, "cached");
    forge.assert_none(NO_RERUN_UPDATE_OR_MERGE, "unreachable origin");
    assert_eq!(git_rev(&forge.repo, "origin/main"), base);
    assert_eq!(head_of(&forge), head);

    git(
        &forge.repo,
        &[
            "remote",
            "set-url",
            "origin",
            &remote.path().to_string_lossy(),
        ],
    );
    forge.ops.lock().unwrap().clear();
    forge.updates.lock().unwrap().clear();

    assert_landed(
        land_now(&forge),
        "the identical cached head lands once origin is reachable",
    );
    forge.assert_sent("pr.merge", 1, "cached");
    assert_eq!(
        forge.sent("pr.merge")[0]["reviewed_head_sha"],
        head.as_str(),
        "cached"
    );
    forge.assert_none(NO_RERUN_OR_UPDATE, "cached");
    assert_eq!(git_rev(&forge.repo, "origin/main"), base);
    let ev = evidence_of(&forge);
    assert_eq!(ev["updated_head"], head.as_str());
    assert!(ev.get("check_recovery").is_none());
    assert_eq!(forge.steps().last(), Some(&Complete));
}

/// [ORB-16185] Required aggregate annotations classify candidate vs inconclusive without spending recovery.
fn a_required_aggregate_failure_is_classified_from_its_source_annotations() {
    let run = |case: &str, clippy: FakeJob, annotated: &'static str, spent: bool| {
        let (_sb, forge, cand, _) = forge_fixture(false, spent);
        forge.job(&cand, clippy);
        forge.with_state(|s| s.aggregate = Some(annotated));

        let err = land_now(&forge).expect_err("a failed required aggregate stops the landing");
        let is_cand = matches!(case, "candidate" | "spent");
        forge.assert_step(pick(is_cand, StopForRequeue, STOP), case);
        let reason = forge.stop_reason();
        let class = if is_cand {
            assert_candidate_requeue_held(&err, &forge, &cand, case);
            assert_eq!(
                reason.contains("the automatic repair is already spent"),
                case == "spent",
                "{case}: {reason}"
            );
            "classified `candidate`"
        } else {
            "classified `inconclusive`"
        };
        let ann = format!("- {annotated}:1 [Uncontrolled data used in path expression]");
        assert_contains(&reason, &[class, "check run 7001 of app 57789", &ann], case);
        forge.assert_none(NO_RERUN_UPDATE_OR_MERGE, case);
    };
    run("candidate", passed(1, 11), "work.txt", false);
    run("spent", passed(1, 11), "work.txt", true);
    run("base_file", passed(1, 11), "README.md", false);
    run(
        "beside_transient",
        failed(1, 11, NETWORK_FLAKE),
        "README.md",
        false,
    );
}

fn required_aggregate_after_recovery(updated: bool) {
    let (_sb, forge, cand, base) = forge_fixture(true, false);
    if updated {
        let fixed = fix_base(&forge.repo);
        inherited_jobs(&forge, &cand, &base, &fixed, passed(3, 31));
        forge.set_after_update(passed(4, 41));
    } else {
        forge.job(&cand, failed(1, 11, NETWORK_FLAKE));
        forge.set_after_rerun(passed(1, 12));
    }
    forge.with_state(|s| s.after_recovery_aggregate = Some("work.txt"));

    land_now(&forge).expect_err("the failed aggregate stops for repair without waiting");

    forge.assert_sent("ci.rerun_failed", usize::from(!updated), "recovery");
    forge.assert_sent("pr.update_branch", usize::from(updated), "recovery");
    forge.assert_sent("pr.status", 2, "recovery");
    forge.assert_sent("ci.check_annotations", 1, "recovery");
    forge.assert_step(StopForRequeue, "recovery");
    forge.assert_reason("recovery", &["classified `candidate`", "check run 7001"]);
    forge.assert_none(&["pr.merge"], "recovery");
}

#[allow(clippy::print_stderr)] // Identify each labelled row in isolated child failure output.
fn a_required_aggregate_after_recovery_is_classified_without_waiting() {
    for (label, updated) in [("after rerun", false), ("after branch update", true)] {
        eprintln!("aggregate recovery row: {label}");
        required_aggregate_after_recovery(updated);
    }
}

fn a_transient_rerun_waits_for_queued_replacement_jobs() {
    let (_sb, forge, head, _) = forge_fixture(true, false);
    let forge = Rc::new(forge);
    forge.job(&head, failed(1, 11, NETWORK_FLAKE));
    forge.with_state(|s| {
        s.after_rerun = Some(passed(1, 12));
        s.queued_rerun = true;
    });
    let (waits, q_forge) = (Rc::new(Cell::new(0)), forge.clone());
    let cap_waits = waits.clone();
    let res = with_vcs_retry_wait(
        move |_| {
            cap_waits.set(cap_waits.get() + 1);
            assert!(
                q_forge.steps().is_empty(),
                "queued work must not stop for repair"
            );
            q_forge.assert_none(&["pr.merge"], "queued");
            q_forge.assert_sent("ci.rerun_failed", 1, "queued");
            q_forge.with_state(|s| {
                assert!(
                    !s.jobs.contains_key(&head),
                    "replacement has not registered"
                );
                let rep = s.after_rerun.take().unwrap();
                s.jobs.insert(head.clone(), rep);
                s.queued_rerun = false;
            });
        },
        || {
            land_with(
                forge.as_ref(),
                json!({"max_wait_seconds": 15, "poll_interval_seconds": 5}),
            )
        },
    );
    assert_landed(res, "the queued rerun eventually passes");
    assert_eq!(waits.get(), 1, "wait only while the replacement is queued");
    forge.assert_sent("pr.merge", 1, "queued rerun");
    forge.assert_none(&["pr.update_branch"], "queued rerun");
    assert_eq!(forge.steps().last(), Some(&Complete));
}

fn git(dir: &Path, args: &[&str]) -> String {
    let cfg = [
        "-c",
        "user.name=Orbit Test",
        "-c",
        "user.email=test@orbit.invalid",
        "-c",
        "commit.gpgsign=false",
    ];
    let out = crate::git_test_support::command()
        .arg("-C")
        .arg(dir)
        .args(cfg)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

// Behavior-distinct rows share one bounded family process.
scenario_family! {
    handoff_landing_contracts_1:
        a_local_candidate_landing_names_its_task_before_the_branch_moves,
        owner_local_landing_refuses_and_preserves_cache_shaped_work,
        a_candidate_that_cannot_fast_forward_records_no_landing_intent,
        a_mismatched_merged_pr_keeps_the_intent_open,
        an_already_landed_landing_holds_when_its_evidence_went_stale,
}

scenario_family! {
    handoff_landing_contracts_2:
        landing_refusals_keep_typed_holds_and_candidate_red_stays_failed,
        a_task_boundary_timeout_before_any_write_holds_the_landing_and_retries_once,
        an_unrelated_record_error_still_fails_the_landing,
        a_task_boundary_timeout_after_a_write_reconciles_the_intent_before_any_mutation,
        a_task_boundary_timeout_while_loading_the_context_holds_the_landing,
        a_task_boundary_that_stays_busy_through_the_stop_still_holds_the_landing,
        a_permanent_context_error_still_fails_the_landing,
        only_a_conflicting_or_stale_base_stops_a_pull_request_for_repair,
        an_owed_hosted_check_must_pass_before_the_owner_merges,
}

scenario_family! {
    handoff_landing_contracts_3:
        unchanged_pending_checks_back_off_to_120_seconds_and_a_change_resets,
        approval_consumes_one_match_even_when_checks_wait,
        completion_hold_rule_added_while_waiting_stops_merge_with_and_without_approval,
        unreadable_completion_hold_config_before_merge_stops_landing,
        approved_held_pull_request_survives_moved_base_and_keeps_all_guards,
        owner_landing_waits_for_exact_required_checks_before_one_verified_merge,
        owner_landing_waits_out_pending_only_block_before_checks_pass,
        owner_landing_waits_for_required_checks_the_head_has_not_reported,
        owner_landing_pending_evidence_never_extends_refusal_or_merge_authority,
        cached_pending_reused_poll_applies_not_owed_pending,
        landing_poll_uses_the_completion_clock_for_elapsed_provider_time,
        optional_check_failure_is_consistent_across_event_orders_and_preserves_gating_checks,
}

scenario_family! {
    handoff_landing_contracts_4:
        a_cached_branch_update_requires_a_fresh_landing_base,
        a_required_aggregate_after_recovery_is_classified_without_waiting,
        a_transient_rerun_waits_for_queued_replacement_jobs,
        owner_landing_waits_for_unknown_then_clean_and_retains_expired_or_blocked_evidence,
        externally_merged_base_chain_lands_after_fetching_the_retained_pull_ref,
        handoff_merge_in_progress_contracts,
        unsent_merge_holds_and_next_attempt_lands,
        recovered_merge_intent_carries_post_handoff_evidence,
        approved_handoff_with_bubblewrap_partial_lands,
        bubblewrap_partial_lands_when_second_artifact_read_fails,
        uncertain_merge_recovery_uses_preflight_bubblewrap_only_for_verified_head,
        a_base_that_moves_before_the_owner_merge_refuses_it,
        a_final_base_read_deadline_expiry_holds_budget_expired_not_stale,
        a_completion_deadline_in_refresh_or_current_gates_holds_instead_of_stopping,
        a_spent_attempt_with_a_live_reservation_stays_retryable,
        a_reservation_that_retries_on_its_own_is_never_diagnosed_as_an_absent_check,
}

/// An expired persisted base-update reservation in `refresh_base` holds as
/// `CompletionBudgetExpired` with no waiting gate, while a fresh attempt
/// deadline expiring in `wait_for_current_gates` propagates to `settle_failure`
/// and holds behind `ForgeObservationUnavailable`.
fn a_completion_deadline_in_refresh_or_current_gates_holds_instead_of_stopping() {
    // 1. refresh_base: expired non-skipped base-update reservation.
    let (_sb, forge, head, base) = passed_forge();
    push_reservation(&forge, "absent_emission", head, base, 1);
    let err = land_now(&forge).expect_err("refresh_base expired reservation holds");
    assert_delivery_refused(
        &err,
        DeliveryRefusal::CompletionBudgetExpired,
        "refresh_base",
    );
    let refusal = assert_waiting_gate(&forge, None, "refresh_base");
    assert_eq!(refusal.observation["base_update_reservation_expired"], true);
    assert_eq!(refusal.observation["reservation_deadline_ms"], 1);
    assert_eq!(refusal.observation["reservation_cause"], "absent_emission");
    assert_contains(
        &refusal.reason.value,
        &[
            "persisted base-update reservation",
            "absent_emission",
            "will not retry automatically",
        ],
        "refresh_base expired reservation reason",
    );
    forge.assert_none(&["pr.merge"], "refresh_base expiry");

    // 2. wait_for_current_gates: adopted branch update hits expired ci.current_gates.
    let (remote, _sb, forge, cand, _) = published_forge(false, false);
    let updated = provider_update(remote.path(), &cand, UpdateShape::CleanMerge);
    forge.with_state(|s| {
        s.head = updated.clone();
        s.gates = vec![json!("budget_expired")].into();
    });
    forge.job(&updated, passed(1, 11));
    let err = land_now(&forge).expect_err("wait_for_current_gates expiry holds");
    assert_delivery_refused(
        &err,
        DeliveryRefusal::ForgeObservationUnavailable,
        "wait_for_current_gates",
    );
    let refusal = assert_waiting_gate(
        &forge,
        Some(LandingWaitGate::ForgeObservationUnavailable),
        "wait_for_current_gates",
    );
    assert_eq!(refusal.observation["completion_budget_expired"], true);
    forge.assert_none(&["pr.merge"], "wait_for_current_gates expiry");
}

/// A reservation that is still running does not turn a spent attempt into an
/// expired reservation: the stop stays behind the forge gate and is retried.
fn a_spent_attempt_with_a_live_reservation_stays_retryable() {
    let (_sb, forge, head, base) = passed_forge();
    push_reservation(&forge, "absent_emission", head, base, 10_000_000);
    let clock = Arc::new(AtomicU64::new(1_000_000));
    // Past the attempt's budget, well inside the reservation's.
    forge.with_state(|s| s.history_clock = Some((clock.clone(), 2_000_000)));
    let now = clock.clone();
    let err = with_prerequisite_clock(
        move || now.load(Ordering::SeqCst),
        |_, _| {},
        || land_with(&forge, json!({"max_wait_seconds": 30})),
    )
    .expect_err("a spent attempt holds");
    assert_delivery_refused(
        &err,
        DeliveryRefusal::ForgeObservationUnavailable,
        "spent attempt",
    );
    assert_waiting_gate(
        &forge,
        Some(LandingWaitGate::ForgeObservationUnavailable),
        "spent attempt",
    );
    forge.assert_none(&["pr.merge"], "spent attempt");
}

/// A reservation that manages its own retries is not a missing one: only a
/// pull request with no reservation is diagnosed for an absent check.
fn a_reservation_that_retries_on_its_own_is_never_diagnosed_as_an_absent_check() {
    for cause in ["base_inherited_refresh", "inherited", "auto_fix_landed"] {
        let (_sb, forge, head, base) = passed_forge();
        // Blocked on a required check this head has never reported.
        let unreported = json!([{"context": "unreported", "app_id": null}]);
        forge.with_state(|s| {
            s.merge_states = ["BLOCKED"].into();
            s.review_decision = Some("APPROVED");
            s.gates =
                vec![json!({"gates_passed":false,"required":unreported,"missing":unreported})]
                    .into();
        });
        push_reservation(&forge, cause, head, base, 1);
        let clock = Arc::new(AtomicU64::new(1_000_000));
        land_with_clock(&clock, true, || {
            land_with(
                &forge,
                json!({"max_wait_seconds": 10, "poll_interval_seconds": 5}),
            )
        })
        .0
        .expect_err("a blocked pull request holds");
        // The hold comes from watching the pull request's required checks,
        // not from a failure before the gates were read.
        assert_waiting_gate(&forge, Some(LandingWaitGate::RequiredChecksPending), cause);
        forge.assert_none(&["ci.emission_evidence", "pr.merge"], cause);
    }
}

fn push_reservation(forge: &FakeForge, cause: &str, head: String, base: String, deadline_ms: u64) {
    let c = &forge.context.candidate;
    let res = PrBaseUpdateReservation {
        execution: "handoff-0".into(),
        repository: c.repository.clone(),
        pr_number: "42".into(),
        head_sha: head,
        head_branch: c.source_branch.clone(),
        base_branch: c.base_branch.clone(),
        base_sha: base,
        deadline_ms,
        evidence: json!({ "cause": cause }),
    };
    forge.push_history(history_row(
        "system",
        PR_BASE_UPDATE_RESERVED_EVENT,
        Some(serde_json::to_string(&res).unwrap()),
    ));
}

/// The owner's merge rereads the base the verdict judged. A retarget or a
/// tip advance while merge capabilities resolve refuses as stale evidence,
/// with no merge intent and no merge request.
fn a_base_that_moves_before_the_owner_merge_refuses_it() {
    for (moved, why) in [
        ("retarget", "now targets base 'other-base'"),
        ("advance", "moved from base-tip to moved-tip"),
    ] {
        let (_sb, forge, _, _) = passed_forge();
        forge.with_state(|s| s.base_move = Some(moved));
        assert_refused_has(
            &land_now(&forge).expect_err(moved),
            DeliveryRefusal::EvidenceStale,
            &[why, "no merge was sent"],
            moved,
        );
        forge.assert_none(&["pr.merge"], moved);
        assert!(
            !forge.steps().iter().any(is_publish),
            "{moved}: no merge intent"
        );
    }
}

/// The owner's final base rereads carry the landing deadline: expiry during
/// either one holds as `delivery_completion_budget_expired`, with no merge
/// intent and no merge request, never as stale evidence. The verdict reads
/// are the first GraphQL and policy reads; the rereads are the second each.
fn a_final_base_read_deadline_expiry_holds_budget_expired_not_stale() {
    for (case, needle) in [
        ("base reread", "base could not be read again"),
        ("policy reread", "base policy could not be read again"),
    ] {
        let (_sb, forge, _, _) = passed_forge();
        forge.with_state(|s| {
            if case == "base reread" {
                s.budget_expired_graphql_read = Some(2);
            } else {
                s.budget_expired_policy_read = Some(2);
            }
        });
        let (result, waits) = land_poll(&forge, 30, 5);
        let err = result.expect_err(case);
        assert_refused_has(
            &err,
            DeliveryRefusal::CompletionBudgetExpired,
            &[
                "delivery_completion_budget_expired",
                needle,
                "no merge was sent",
            ],
            case,
        );
        assert!(
            !err.to_string().contains("delivery_evidence_stale"),
            "{case}: {err}"
        );
        assert!(waits.is_empty(), "{case}: expiry refuses without repolling");
        forge.assert_sent("pr.merge", 0, case);
        assert!(
            !forge.steps().iter().any(is_publish),
            "{case}: no merge intent"
        );
        forge.assert_step(STOP, case);
    }
}

fn unsent_merge_holds_and_next_attempt_lands() {
    // 1. Unsent merge with failing Stop write holds and reopens outbox on retry.
    let (_sb, forge, _, _) = passed_forge();
    forge.with_state(|s| s.merge_not_sent = true);
    *forge.fail_stop.lock().unwrap() = true;
    let err = land_now(&forge).expect_err("unrecorded stop holds");
    assert_refused_has(
        &err,
        DeliveryRefusal::ForgeObservationUnavailable,
        &[
            "candidate stays in review",
            "no stop or waiting gate was recorded",
            "owner's landing outbox reopens",
            "`orbit task retry-handoff`",
        ],
        "unrecorded stop",
    );
    assert!(matches!(
        forge.steps().as_slice(),
        [PublishIntent { .. }, ResolveIntent { merged: false, .. }]
    ));
    let before = forge.ops.lock().unwrap().len();
    assert_landed(land_now(&forge), "retry after unrecorded stop");
    let ops = forge.ops.lock().unwrap();
    let retry = &ops[before..];
    assert!(
        retry.iter().position(|(op, _)| op == "pr.status").unwrap()
            < retry.iter().position(|(op, _)| op == "pr.merge").unwrap(),
        "retry rechecks candidate before merging: {retry:?}"
    );
    drop(ops);
    forge.assert_sent("pr.merge", 2, "one unsent merge and one retry");

    // 2. Unsent merge with recorded Stop resolves unmerged and retries cleanly.
    let (_sb, forge, _, _) = passed_forge();
    forge.with_state(|s| s.merge_not_sent = true);
    assert_delivery_refused(
        &land_now(&forge).expect_err("unsent merge holds"),
        DeliveryRefusal::ForgeObservationUnavailable,
        "unsent merge",
    );
    let updates = forge.updates.lock().unwrap().clone();
    assert!(matches!(updates[0].step, PublishIntent { .. }));
    assert!(
        updates
            .iter()
            .any(|u| matches!(u.step, ResolveIntent { merged: false, .. }))
    );
    assert!(
        updates
            .iter()
            .any(|u| u.step == STOP && u.evidence.contains("forge_observation_unavailable"))
    );
    forge.assert_sent("pr.merge", 1, "only the unsent request in first attempt");
    assert_landed(land_now(&forge), "retry after unsent merge");
    forge.assert_sent("pr.merge", 2, "one retry after the unsent request");

    // 3. Uncertain merge after send reconciles without resending.
    let (_sb, mut forge, _, _) = passed_forge();
    forge.with_state(|s| s.merge_errors = vec![(true, "timeout after send".into())].into());
    assert!(
        land_now(&forge)
            .expect_err("uncertain merge fails")
            .to_string()
            .contains("timeout after send")
    );
    let intent = publish_intent_id(&forge);
    assert!(!forge.steps().iter().any(is_resolve));
    forge.context.unresolved_merge_intent = Some(intent);
    assert_landed(land_now(&forge), "reconcile uncertain merge");
    forge.assert_sent("pr.merge", 1, "uncertain merge is never resent");
}

#[cfg(unix)]
scenario_family! {
    handoff_landing_contracts_5:
        adopted_provider_head_accepts_readable_empty_policy,
        adopted_provider_head_accepts_authentic_legacy_success,
        adopted_provider_head_refuses_unavailable_or_unsatisfied_policy,
}

scenario_family! {
    handoff_landing_contracts_6:
        untouched_failure_reruns_once_after_fresh_base_pass,
        suspicion_only_history_cannot_admit_repair_from_a_non_pr_run,
        untouched_failure_uses_a_fresh_pass_behind_the_moving_tip,
        untouched_failure_requires_the_same_signature_unchanged_head_rerun,
        untouched_failure_escalates_after_configured_base_ci_cycles,
        base_suspect_failure_on_a_proven_green_base_requeues_the_candidate,
        untouched_failure_on_a_moved_tip_follows_the_fresh_base_check,
        a_candidate_caused_check_failure_requeues_the_candidate,
}

scenario_family! {
    handoff_landing_contracts_7:
        a_check_failure_inherited_from_the_base_updates_the_branch_and_lands,
        an_approved_held_pull_request_stops_on_an_inherited_failure_without_updating,
        inherited_landing_waits_for_a_later_passing_base_and_updates_again,
        landing_accepts_two_clean_operator_base_merges_and_refuses_a_dirty_hop,
        an_inherited_failure_that_survives_the_branch_update_gets_one_repair,
        a_branch_update_is_verified_against_the_base_it_merged,
}

scenario_family! {
    handoff_landing_contracts_8:
        untouched_failure_with_a_passing_base_repairs_when_its_retry_is_unreadable,
        unreadable_retry_evidence_stops_the_landing_naming_the_read_failure,
        an_unreadable_log_and_a_spent_transient_rerun_hold_the_landing,
        a_transient_check_failure_respects_the_configured_retry_limit,
        a_check_failure_whose_evidence_cannot_be_read_spends_nothing,
        a_required_aggregate_failure_is_classified_from_its_source_annotations,
        a_failed_rerun_request_records_error_and_settles_without_blaming_base,
        an_unattributed_classification_failed_rerun_recovers_under_same_reservation,
        review_owed_checks_are_judged_on_the_newest_read,
        a_pending_poll_does_not_reuse_an_earlier_polls_owed_check_failure,
}

#[cfg(unix)]
scenario_family! {
    handoff_landing_contracts_9:
        untouched_failure_checks_push_history_through_the_real_adapter,
        transient_non_pull_request_rerun_is_refused_without_retrying,
}

#[cfg(unix)]
fn adopted_provider_head_accepts_readable_empty_policy() {
    crate::pr_landing::adopted_policy_cases(&["empty", "no-rule"]);
}

#[cfg(unix)]
fn adopted_provider_head_accepts_authentic_legacy_success() {
    crate::pr_landing::adopted_policy_cases(&["success"]);
}

#[cfg(unix)]
fn adopted_provider_head_refuses_unavailable_or_unsatisfied_policy() {
    const CASES: &str = "unavailable pending failed wrong-head foreign wrong-row foreign-row foreign-host shadow-pending app-bound";
    crate::pr_landing::adopted_policy_cases(&CASES.split_whitespace().collect::<Vec<_>>());
}

fn landing_poll_uses_the_completion_clock_for_elapsed_provider_time() {
    let (_sb, forge, _) = pending_forge(vec![blocked_aggregate()], |h| {
        vec![pending_policy(h, "QUEUED", true)]
    });
    let clock = Rc::new(Cell::new(1_000_u64));
    let (now, waited) = (clock.clone(), clock.clone());
    let waits = Rc::new(RefCell::new(Vec::new()));
    let rec = waits.clone();
    let res = with_prerequisite_clock(
        move || {
            let cur = now.get();
            if cur == 1_000 {
                now.set(7_000);
            }
            cur
        },
        |_, _| {},
        || {
            with_vcs_retry_wait(
                move |d| {
                    rec.borrow_mut().push(d.as_secs());
                    waited.set(waited.get() + d.as_secs() * 1_000);
                },
                || {
                    land_with(
                        &forge,
                        json!({"max_wait_seconds": 10, "poll_interval_seconds": 5}),
                    )
                },
            )
        },
    );
    assert!(res.is_err(), "a pending check must stop at the deadline");
    assert_eq!(
        *waits.borrow(),
        [4],
        "provider time consumes the same budget as waits"
    );
    forge.assert_sent("pr.merge", 0, "pending check");
}

fn owner_landing_waits_for_unknown_then_clean_and_retains_expired_or_blocked_evidence() {
    let run = |name: &str, states: &[&'static str], review: &'static str, why: &str, cls: &str| {
        let (_sb, forge, _, _) = passed_forge();
        forge.with_state(|s| {
            s.merge_states = states.iter().copied().collect();
            s.review_decision = Some(review);
        });
        let max = pick(name == "settles", 15, 0);
        let res = land_with(
            &forge,
            json!({"max_wait_seconds": max, "poll_interval_seconds": 5}),
        );
        if name == "settles" {
            assert_landed(res, name);
            forge.assert_sent("pr.merge", 1, name);
            forge.assert_sent("pr.status", 4, name);
        } else {
            assert!(res.is_err(), "{name}");
            forge.assert_sent("pr.status", 1, name);
            forge.assert_none(&["pr.merge"], name);
            forge.assert_step(STOP, name);
            assert!(owner_refusal(&forge).reason.value.contains(why), "{name}");
            let seen = evidence_of(&forge);
            assert_eq!(
                seen["observation"]["pr"]["merge_state"]["value"], states[0],
                "{name}"
            );
            assert_eq!(
                seen["observation"]["classification"]["value"], cls,
                "{name}"
            );
        }
    };
    with_vcs_retry_wait(
        |_| {},
        || {
            let wait = "did not reach a merged state";
            run("settles", &["UNKNOWN", "PENDING", "CLEAN"], "", "", "");
            run("expires", &["UNKNOWN"], "", wait, "pending");
            let rev = "review is required (REVIEW_REQUIRED)";
            run(
                "review",
                &["BLOCKED"],
                "REVIEW_REQUIRED",
                rev,
                "required_check_refusal",
            );
            run("administrative", &["BLOCKED"], "", wait, "pending");
        },
    );
}

fn landing_refusals_keep_typed_holds_and_candidate_red_stays_failed() {
    use DeliveryRefusal as DR;
    let run = |case: &str, st: &'static str, rev: &'static str, rollup: Value, refu: Option<DR>| {
        let mut host = OpenPullRequestHost::new(st, rollup);
        host.review_decision = rev;
        let def = json!([{"id":"land","spec":{"type":"deterministic","action":"handoff_land","config":{}},"default_input":{"handoff_id":"handoff-1","task_id":TASK_ID,"max_wait_seconds":0}}]);
        let job = super::v2_runtime::job_asset(def);
        let audit = tempdir().unwrap();
        let (writer, _, _) = super::v2_runtime::build_writer_and_sinks(audit.path(), RUN_ID);
        let err =
            execute_job_with_resume(&job, json!({}), RUN_ID, writer, &host, None).unwrap_err();
        let got = HeldFailure::of(Some(err.failure_code()), Some(&err.to_string()));
        let exp = refu.map(HeldFailure::DeliveryRefused);
        assert_eq!(got, exp, "{case}: {err}");
        if let Some(refusal) = refu {
            let ok =
                matches!(&err, DispatchError::DeliveryRefused { refusal: a, .. } if *a == refusal);
            assert!(ok, "{case}: {err}");
            assert_eq!(err.failure_code(), refusal.error_code());
            let orb = dispatch_error_to_orbit(err);
            assert!(matches!(orb, OrbitError::DeliveryRefused { refusal: a, .. } if a == refusal));
        }
        assert!(
            host.steps().iter().any(|s| matches!(s, Stop { .. })),
            "{case}"
        );
        assert!(!host.sent_ops().iter().any(|op| op == "pr.merge"), "{case}");
    };
    let (e, f) = (
        json!([]),
        json!([{"name":"test","status":"COMPLETED","conclusion":"FAILURE"}]),
    );
    run(
        "conflict",
        "DIRTY",
        "",
        e.clone(),
        Some(DR::LandingConflict),
    );
    run("draft", "DRAFT", "", e.clone(), Some(DR::PullRequestDraft));
    run(
        "review",
        "BLOCKED",
        "REVIEW_REQUIRED",
        e.clone(),
        Some(DR::RequirementsUnsatisfied),
    );
    run("candidate_red", "BLOCKED", "APPROVED", f, None);
    run("unreadable_review", "BLOCKED", "unknown", e, None);
}

fn externally_merged_base_chain_lands_after_fetching_the_retained_pull_ref() {
    let (remote, _sb, forge, cand, _) = published_forge(false, false);
    let first = provider_update(remote.path(), &cand, UpdateShape::CleanMerge);
    let head = provider_update(remote.path(), &first, UpdateShape::CleanMerge);
    let tree = git_rev(remote.path(), &format!("{head}^{{tree}}"));
    let merged = commit_tree(remote.path(), &tree, &["main"], "external squash merge");
    git(remote.path(), &["update-ref", "refs/heads/main", &merged]);
    git(remote.path(), &["update-ref", "refs/pull/42/head", &head]);
    git(remote.path(), &["update-ref", "-d", "refs/heads/orbit/T1"]);
    forge.with_state(|s| (s.head, s.merged, s.merge_commit) = (head.clone(), true, Some(merged)));
    assert_landed(
        land_now(&forge),
        "a clean externally merged chain completes",
    );
    forge.assert_none(NO_MERGE_OR_UPDATE, "already merged");
    assert_eq!(git_rev(&forge.repo, "FETCH_HEAD"), head);
    let updates = forge.updates.lock().unwrap();
    let comp = updates
        .iter()
        .find(|u| u.step == Complete)
        .expect("completes from external merge");
    let ev: Value = serde_json::from_str(&comp.evidence).unwrap();
    assert_eq!(
        ev["external_merge"], true,
        "completion records external merge"
    );
}

fn approved_handoff_with_bubblewrap_partial_lands() {
    let report = json!({"run_id":"run-1","criteria":[
        {"criterion": 1, "status": "partial", "reason": "deferred",
         "owed_to": "bubblewrap_tests", "bubblewrap_tests": ["orbit-engine example::test"]},
        {"criterion":2,"status":"unmet","reason":"operator accepted"}
    ]});
    for (approved, blocked) in [(true, false), (false, false), (true, true)] {
        let (_sb, mut forge, _, _) = passed_forge();
        forge.context.operator_approved = approved;
        forge.push_history(history_row(
            "system",
            UNMET_CRITERIA_REPORTED_EVENT,
            Some(report.to_string()),
        ));
        if blocked {
            forge.with_state(|s| {
                s.merge_states = ["BLOCKED"].into();
                s.review_decision = Some("REVIEW_REQUIRED");
            });
        }
        let outcome = land_now(&forge);
        if approved && !blocked {
            assert_landed(outcome, "approved partial");
            forge.assert_sent("pr.merge", 1, "approved handoff merges once");
        } else {
            assert!(
                outcome.is_err(),
                "unapproved coverage or required review must hold"
            );
            forge.assert_none(&["pr.merge"], "landing must not bypass its gates");
        }
    }
}

fn bubblewrap_partial_report(test: &str) -> TaskHistoryEntry {
    let report = json!({"run_id": "run-1", "criteria": [
        {"criterion": 1, "status": "partial", "reason": "deferred",
         "owed_to": "bubblewrap_tests", "bubblewrap_tests": [test]}
    ]});
    history_row(
        "system",
        UNMET_CRITERIA_REPORTED_EVENT,
        Some(report.to_string()),
    )
}

fn bubblewrap_coverage_evidence(
    head: &str,
    tests: &[&str],
) -> orbit_types::workflow::ObservedEvidence {
    let mut coverage = orbit_types::workflow::ObservedEvidence::new(
        orbit_types::workflow::PostHandoffEvidence::BubblewrapTests,
        format!("hosted Linux CI passed on head {head}"),
    );
    coverage.bubblewrap_tests = tests.iter().map(|test| (*test).to_string()).collect();
    coverage
}

fn bubblewrap_partial_lands_when_second_artifact_read_fails() {
    let test_id = "orbit-engine example::test";
    for case in ["synchronous", "in_progress"] {
        let (_sb, forge, head, _) = passed_forge();
        forge.push_history(bubblewrap_partial_report(test_id));
        forge.with_state(|s| {
            s.policies = vec![completed_check_policy(&head, "SUCCESS", Some(&[]))].into();
            if case == "in_progress" {
                s.merge_in_progress = Some(true);
            }
            s.bubblewrap = vec![
                Ok(Some(bubblewrap_coverage_evidence(&head, &[test_id]))),
                Err("transient artifact read failure".into()),
            ]
            .into();
        });
        assert_landed(
            land_with(
                &forge,
                json!({"max_wait_seconds": 30, "poll_interval_seconds": 5}),
            ),
            case,
        );
        forge.assert_sent("pr.merge", 1, case);
        assert_bubblewrap_settled(&forge, case);
        assert_eq!(
            forge.state.lock().unwrap().bubblewrap_calls,
            vec![(42, head)],
            "{case}: verified preflight head once"
        );
    }
}

fn uncertain_merge_recovery_uses_preflight_bubblewrap_only_for_verified_head() {
    let test_id = "orbit-engine example::test";
    // Matching verified head: uncertain merge reconciles using persisted preflight.
    {
        let (_sb, mut forge, head, _) = passed_forge();
        forge.push_history(bubblewrap_partial_report(test_id));
        forge.with_state(|s| {
            s.policies = vec![completed_check_policy(&head, "SUCCESS", Some(&[]))].into();
            s.bubblewrap = vec![
                Ok(Some(bubblewrap_coverage_evidence(&head, &[test_id]))),
                Err("transient artifact read failure".into()),
            ]
            .into();
            s.merge_errors = vec![(true, "connection reset after merge".into())].into();
        });
        assert!(
            land_now(&forge)
                .expect_err("first attempt stops on uncertain merge")
                .to_string()
                .contains("connection reset after merge")
        );
        let intent_id = publish_intent_id(&forge);
        forge.updates.lock().unwrap().clear();
        forge.context.unresolved_merge_intent = Some(intent_id);
        assert_landed(
            land_now(&forge),
            "uncertain merge recovery at verified head",
        );
        forge.assert_sent("pr.merge", 1, "reconciliation never sends another merge");
        assert!(
            matches!(forge.steps()[0], ResolveIntent { merged: true, .. }),
            "reconciled intent resolved merged first"
        );
        assert_bubblewrap_settled(&forge, "matching verified head");
        assert_eq!(
            forge.state.lock().unwrap().bubblewrap_calls,
            vec![(42, head)],
            "recovery consumes persisted preflight for matching head"
        );
    }
    // Head mismatch: preflight for old head must not settle merged new_head.
    {
        let (remote, _sb, mut forge, cand, _) = published_forge(false, false);
        let new_head = provider_update(remote.path(), &cand, UpdateShape::CleanMerge);
        let tree = git_rev(remote.path(), &format!("{new_head}^{{tree}}"));
        let merged = commit_tree(remote.path(), &tree, &["main"], "merged updated head");
        git(remote.path(), &["update-ref", "refs/heads/main", &merged]);
        git(
            remote.path(),
            &["update-ref", "refs/pull/42/head", &new_head],
        );
        forge.push_history(bubblewrap_partial_report(test_id));
        let intent_id = "handoff-1:42".to_string();
        let proof = json!({
            "sending": "pull_request_merge",
            "pull_request": 42,
            "strategy": "squash",
            "candidate": cand,
            "head": cand,
            "post_handoff_evidence": [bubblewrap_coverage_evidence(&cand, &[test_id])],
        })
        .to_string();
        forge.push_history(history_row(
            "owner-landing",
            "claim_merge_intent",
            Some(serde_json::to_string(&(&intent_id, false, proof)).unwrap()),
        ));
        forge.context.unresolved_merge_intent = Some(intent_id);
        forge.with_state(|s| {
            s.head = new_head.clone();
            s.merged = true;
            s.merge_commit = Some(merged);
            s.policies = vec![completed_check_policy(&new_head, "SUCCESS", Some(&[]))].into();
            s.bubblewrap = vec![Err("transient artifact read failure".into())].into();
        });
        assert_landed(land_now(&forge), "head mismatch reconciliation");
        forge.assert_none(&["pr.merge"], "no merge sent during reconciliation");
        let seen = orbit_types::workflow::ObservedEvidence::from_completion_evidence(
            &complete_evidence(&forge),
        );
        assert!(
            !seen
                .iter()
                .any(|e| e.kind == orbit_types::workflow::PostHandoffEvidence::BubblewrapTests),
            "preflight for old head must not apply to new_head: {seen:?}"
        );
        let settlement = orbit_types::workflow::UnmetCriteriaReport::settle(
            &forge.history.lock().unwrap(),
            &seen,
        );
        assert!(
            settlement.hold.is_some() && settlement.met.is_none(),
            "missing coverage for new_head keeps criterion held: {settlement:?}"
        );
        assert_eq!(
            forge.state.lock().unwrap().bubblewrap_calls,
            vec![(42, new_head)],
            "mismatch falls back to fresh lookup for the merged head"
        );
    }
}

/// A current unmet-criteria report with one partial criterion owed to each kind.
fn owed_report(kinds: &[&str]) -> TaskHistoryEntry {
    let criteria: Vec<Value> = kinds
        .iter()
        .enumerate()
        .map(|(i, kind)| {
            json!({"criterion": i + 1, "status": "partial", "reason": "owed", "owed_to": kind})
        })
        .collect();
    let report = json!({"run_id": "run-1", "criteria": criteria});
    history_row(
        "system",
        UNMET_CRITERIA_REPORTED_EVENT,
        Some(report.to_string()),
    )
}

fn multi_check_policy(
    head: &str,
    rollup_nodes: Vec<Value>,
    classic: Option<Vec<Value>>,
    effective_rules: Option<Value>,
) -> Value {
    let mut pr = json!({
        "headRefOid": head,
        "baseRefName": "main",
        "commits": {
            "nodes": [{
                "commit": {
                    "oid": head,
                    "statusCheckRollup": {
                        "contexts": {
                            "pageInfo": {"hasNextPage": false},
                            "nodes": rollup_nodes,
                        }
                    }
                }
            }]
        }
    });
    if let Some(checks) = classic {
        pr["baseRef"] = json!({
            "branchProtectionRule": {
                "requiredStatusChecks": checks
            }
        });
    } else {
        pr["baseRef"] = json!({
            "branchProtectionRule": null
        });
    }
    let mut response = json!({
        "pull_request": pr,
        "classic_protection": {"absent": true},
    });
    if let Some(rules) = effective_rules {
        response["effective_rules"] = rules;
    }
    response
}

fn check_node(name: &str, app_id: Option<u64>, required: bool, conclusion: &str) -> Value {
    json!({
        "__typename": "CheckRun",
        "name": name,
        "status": "COMPLETED",
        "conclusion": conclusion,
        "isRequired": required,
        "checkSuite": {
            "app": app_id.map(|id| json!({"databaseId": id})),
            "workflowRun": {"workflow": {"databaseId": 10, "name": "CI"}}
        }
    })
}

fn recovered_merge_intent_carries_post_handoff_evidence() {
    #[derive(Clone, Copy)]
    enum Pol {
        Done(&'static str, Option<&'static [&'static str]>, u8),
        Pending(&'static str, &'static str),
        Auth,
        Multi(u8, u8, u8, bool),
        TruncRules,
    }
    const B: u8 = 1;
    const T: u8 = 2;
    const BT: u8 = 3;
    const ER: u8 = 4;
    let nodes = |k: u8| {
        let b = check_node("Build", Some(1), true, "SUCCESS");
        match k {
            0 => vec![b],
            1 => vec![b, check_node("Test", Some(1), false, "SUCCESS")],
            2 => vec![b, check_node("Test", Some(1), true, "SUCCESS")],
            3 => vec![b, check_node("Test", Some(1), false, "FAILURE")],
            _ => vec![b, check_node("Test", Some(2), false, "SUCCESS")],
        }
    };
    let pairs = |mask: u8| -> Vec<(&'static str, u64)> {
        let mut out = Vec::new();
        if mask & B != 0 {
            out.push(("Build", 1));
        }
        if mask & T != 0 {
            out.push(("Test", 1));
        }
        out
    };
    let build = |hd: &str, pol: Pol| -> Value {
        match pol {
            Pol::Auth => json!("auth"),
            Pol::Pending(target, st) => {
                pending_policy(if target.is_empty() { hd } else { target }, st, true)
            }
            Pol::Done(conc, hist, m) => {
                let mut p = completed_check_policy(hd, conc, hist);
                match m {
                    1 => {
                        policy_commit(&mut p)["checkSuites"]["nodes"][0]["workflowRun"]["workflow"]
                            ["databaseId"] = json!(11)
                    }
                    2 => {
                        policy_commit(&mut p)["checkSuites"]["nodes"][0]["app"]["databaseId"] =
                            json!(2)
                    }
                    3 => policy_commit(&mut p)["checkSuites"]["nodes"][0]["app"] = Value::Null,
                    4 => policy_first(&mut p)["checkSuite"]["app"] = Value::Null,
                    5 => {
                        policy_commit(&mut p)["checkSuites"]["pageInfo"]["hasNextPage"] =
                            json!(true)
                    }
                    6 => policy_first(&mut p)["checkSuite"] = Value::Null,
                    7 => p["pull_request"]["baseRef"] = Value::Null,
                    _ => {}
                }
                p
            }
            Pol::Multi(nd, cl, rs, rest) => {
                let c_v = (cl & BT != 0).then(|| {
                    pairs(cl)
                        .into_iter()
                        .map(|(c, a)| json!({"context":c,"app":{"databaseId":a}}))
                        .collect()
                });
                let r_v = if rs & BT != 0 {
                    let xs: Vec<_> = pairs(rs)
                        .into_iter()
                        .map(|(c, a)| json!({"context":c,"integration_id":a}))
                        .collect();
                    Some(json!([{
                        "type": "required_status_checks",
                        "parameters": {"required_status_checks": xs},
                    }]))
                } else {
                    (rs & ER != 0).then(|| json!([]))
                };
                let mut p = multi_check_policy(hd, nodes(nd), c_v, r_v);
                if rest {
                    p["classic_protection"] = json!({
                        "required_status_checks": {
                            "checks": [{"context": "Test", "app_id": 1}],
                        },
                    });
                }
                p
            }
            Pol::TruncRules => {
                let rs: Vec<_> = (0..100)
                    .map(|_| json!({"type":"non_fast_forward"}))
                    .collect();
                multi_check_policy(
                    hd,
                    nodes(0),
                    Some(vec![json!({"context":"Build","app":{"databaseId":1}})]),
                    Some(Value::Array(rs)),
                )
            }
        }
    };
    let check_kinds = |f: &FakeForge, l: &str, exp: &[&str]| {
        let ev: Value = serde_json::from_str(&complete_evidence(f)).unwrap();
        let arr = ev["post_handoff_evidence"]
            .as_array()
            .unwrap_or_else(|| panic!("{l}: {ev}"));
        let got: Vec<_> = arr.iter().map(|s| s["kind"].as_str().unwrap()).collect();
        assert_eq!(got, exp, "{l}");
    };
    let run = |l: &str, unr: bool, pol: Pol, met: bool| {
        let (_sb, mut f, h, _) = forge_fixture(false, false);
        if unr {
            f.context.unresolved_merge_intent = Some("handoff-1:42".into());
        }
        f.push_history(owed_report(&["merged", "required_checks"]));
        let p = build(&h, pol);
        f.with_state(|s| {
            s.merged = true;
            s.policies = vec![p].into();
        });
        assert_landed(land_now(&f), l);
        f.assert_none(&["pr.merge"], l);
        if unr {
            assert!(
                matches!(f.steps()[0], ResolveIntent { merged: true, .. }),
                "{l}"
            );
            f.assert_sent("pr.required_checks", 1, l);
        }
        check_kinds(
            &f,
            l,
            if met {
                &["merged", "required_checks"]
            } else {
                &["merged"]
            },
        );
    };
    let r = |l: &str, pol: Pol, met: bool| run(l, true, pol, met);
    let rd = |l: &str, c: &'static str, h: Option<&'static [&'static str]>, m: u8, met: bool| {
        r(l, Pol::Done(c, h, m), met)
    };
    let rm = |l: &str, nd: u8, cl: u8, rs: u8, rest: bool, met: bool| {
        r(l, Pol::Multi(nd, cl, rs, rest), met)
    };
    let (cl, emp): (Option<&[&str]>, Option<&[&str]>) = (Some(&["clippy"]), Some(&[]));
    rd("successful rerun after failure", "SUCCESS", cl, 0, true);
    r("pending", Pol::Pending("", "IN_PROGRESS"), false);
    r(
        "other head",
        Pol::Pending("0000000000000000000000000000000000000000", "COMPLETED"),
        false,
    );
    r("unreadable", Pol::Auth, false);
    rd("unrelated workflow", "SKIPPED", cl, 1, true);
    rd("unrelated app", "NEUTRAL", cl, 2, true);
    rd("unresolved failed identity", "SKIPPED", cl, 3, false);
    rd("unresolved required identity", "NEUTRAL", emp, 4, false);
    rd("truncated history", "SKIPPED", emp, 5, false);
    rd("success with unresolved identity", "SUCCESS", None, 6, true);
    rd("skipped after failure", "SKIPPED", cl, 0, false);
    rd("neutral after failure", "NEUTRAL", cl, 0, false);
    rd(
        "skipped with inconclusive history",
        "SKIPPED",
        None,
        0,
        false,
    );
    rd(
        "neutral with inconclusive history",
        "NEUTRAL",
        None,
        0,
        false,
    );
    rd(
        "skipped with complete never-failed history",
        "SKIPPED",
        emp,
        0,
        true,
    );
    rm("classic missing configured check", 0, BT, ER, false, false);
    rm("ruleset missing configured check", 0, 0, BT, false, false);
    rm("configured check wrong app", 4, BT, ER, false, false);
    rm("classic and ruleset both covered", 2, B, T, false, true);
    rd(
        "unknown classic policy (baseRef null)",
        "SUCCESS",
        emp,
        7,
        false,
    );
    rm(
        "unknown ruleset (effective_rules omitted)",
        0,
        B,
        0,
        false,
        false,
    );
    r("truncated ruleset policy", Pol::TruncRules, false);
    rm("REST classic unreported check", 0, 0, B, true, false);
    // Formation's shape: admins are not enforced, so GitHub flags the
    // classic check optional to the admin token that reads it.
    rm("REST classic check passes unflagged", 1, 0, B, true, true);
    rm("REST classic check fails unflagged", 3, 0, B, true, false);
    rm("REST classic check passes other app", 4, 0, B, true, false);
    rm("empty branch policy", 0, 0, ER, false, false);

    let (_sb, mut f, _, _) = forge_fixture(false, false);
    f.context.unresolved_merge_intent = Some("handoff-1:42".into());
    f.push_history(owed_report(&["merged"]));
    f.with_state(|s| s.merged = true);
    assert_landed(land_now(&f), "merge-only partial");
    f.assert_none(&["pr.merge", "pr.required_checks"], "merge-only partial");
    check_kinds(&f, "merge-only partial", &["merged"]);
    run(
        "already-merged settle_merged with missing configured check",
        false,
        Pol::Multi(0, BT, ER, false),
        false,
    );
    run(
        "already-merged settle_merged with all configured checks covered",
        false,
        Pol::Multi(2, BT, ER, false),
        true,
    );
}

fn handoff_merge_in_progress_contracts() {
    let run_case = |l: &str,
                    max_w: u64,
                    m: bool,
                    on: Option<u32>,
                    ts: Option<u64>,
                    ew: &[u64],
                    rd: usize,
                    rm: bool,
                    out: Option<&str>| {
        let (_sb, f, head, _) = passed_forge();
        let clock = Arc::new(AtomicU64::new(1_000_000));
        f.with_state(|s| {
            s.merge_in_progress = Some(m);
            s.in_progress_merged_on_read = on;
            s.in_progress_clock = ts.map(|t| (clock.clone(), t));
        });
        let inp = json!({"max_wait_seconds": max_w, "poll_interval_seconds": 5});
        let (res, waits) = if ts.is_some() {
            land_with_clock(&clock, false, || land_with(&f, inp))
        } else {
            counted_land(&f, inp)
        };
        match out {
            None => {
                let landed = res.expect(l);
                assert!(
                    landed["phase"] == "landed"
                        && landed["evidence"]["delivery"]["head_sha"] == head,
                    "{l}: {landed}"
                );
            }
            Some("ceiling") => {
                let err = res.expect_err(l);
                assert_refused_has(
                    &err,
                    DeliveryRefusal::MergeInProgress,
                    &["already in progress", "read-only observations"],
                    l,
                );
                assert!(
                    !err.to_string().contains("one re-read") && f.steps().contains(&STOP),
                    "{l}: {err}"
                );
            }
            Some(exp) => assert!(
                res.expect_err(l).to_string().contains(exp) && f.steps().contains(&STOP),
                "{l}"
            ),
        }
        assert_eq!(waits, ew, "{l}: {waits:?}");
        f.assert_sent("pr.merge", 1, l);
        f.assert_sent("pr.status", rd, l);
        assert!(
            f.steps()
                .iter()
                .any(|s| matches!(s, ResolveIntent { merged, .. } if *merged == rm)),
            "{l}: ResolveIntent(merged={rm})"
        );
    };
    let tm = Some("did not reach a merged state within 5s");
    let ok = |l: &str, m: bool, on: Option<u32>, ew: &[u64], rd: usize| {
        run_case(l, 30, m, on, None, ew, rd, true, None)
    };
    let timeout =
        |l: &str, ts: Option<u64>, ew: &[u64]| run_case(l, 5, false, None, ts, ew, 2, false, tm);
    ok("first read merged", true, None, &[], 2);
    ok("third read merged", false, Some(3), &[5, 5], 4);
    run_case(
        "observation ceiling holds",
        30,
        false,
        None,
        None,
        &[5, 5],
        4,
        false,
        Some("ceiling"),
    );
    timeout("deadline ends observations", None, &[5]);
    timeout("partial budget wait", Some(1_004_000), &[1]);
    timeout("past deadline reads once", Some(2_000_000), &[]);
}

/// Replays both observed Formation event orders under fixed head, base and
/// branch policy (`ci (ubuntu-latest)` and `ci (macos-latest)` required,
/// `Test evidence / evidence` optional), verifies identical landing treatment
/// regardless of check completion order (including lagging BLOCKED and
/// admin-token classic protection), distinguishes optional, required and
/// review-owed checks in landing records, and preserves required/owed failure
/// refusal and single-rerun recovery.
fn optional_check_failure_is_consistent_across_event_orders_and_preserves_gating_checks() {
    let sc = |k: char| match k {
        'P' => ("COMPLETED", "SUCCESS"),
        'R' => ("IN_PROGRESS", ""),
        _ => ("COMPLETED", "FAILURE"),
    };
    let cr = |n: &str, w: &str, k: char| {
        let (st, co) = sc(k);
        check_run(n, w, st, co)
    };
    let cn = |n: &str, w: &str, k: char, r: bool| {
        let (st, co) = sc(k);
        check_node_wf(n, w, st, co, r)
    };
    let ub = |k| cr("ci (ubuntu-latest)", "CI", k);
    let mc = |k| cr("ci (macos-latest)", "CI", k);
    let cl = |k| cr("clippy", "CI", k);
    let ev = || cr("evidence", "Test evidence", 'F');
    let fp = |h: &str, u: char, m: char, e: char, r: bool| {
        policy_with_nodes(
            h,
            vec![
                cn("ci (ubuntu-latest)", "CI", u, r),
                cn("ci (macos-latest)", "CI", m, r),
                cn("evidence", "Test evidence", e, false),
            ],
        )
    };
    let fr = || rest_classic_policy(&[("ci (ubuntu-latest)", None), ("ci (macos-latest)", None)]);
    let um_ok = &[
        ("ci (ubuntu-latest)", "Passed"),
        ("ci (macos-latest)", "Passed"),
    ];
    let ev_opt = &[("evidence", "Failed")];
    let seed = |f: &FakeForge, os: Vec<Value>, ps: Vec<Value>, rs: Option<Value>| {
        f.with_state(|s| {
            s.observations = os.into();
            s.policies = ps.into();
            s.rest_policy = rs;
        });
    };
    let f_obs = |ms: &str, u: char, m: char| obs(ms, json!([ub(u), mc(m), ev()]));

    // 1. Event-order consistency.
    let order = |label: &str, os: Vec<Value>, ps: Vec<(char, char)>| {
        let (_sb, f, h, _) = forge_fixture(false, false);
        seed(
            &f,
            os,
            ps.into_iter()
                .map(|(u, m)| fp(&h, u, m, 'F', true))
                .collect(),
            Some(fr()),
        );
        let landed = land_poll(&f, 30, 5)
            .0
            .unwrap_or_else(|e| panic!("{label}: must merge: {e}"));
        assert_eq!(landed["phase"], "landed", "{label}");
        f.assert_none(
            &["ci.commit_jobs", "ci.rerun_failed", "pr.update_branch"],
            label,
        );
        f.assert_sent("pr.merge", 1, label);
        let ck = &landed["evidence"]["checks"];
        assert!(
            ck["state"] == "collected" && ck["policy"] == "branch_rules",
            "{label}: {ck}"
        );
        assert_check_categories(ck, um_ok, &[], ev_opt, label);
    };
    order(
        "optional_fails_before_required_finish",
        vec![
            f_obs("BLOCKED", 'R', 'R'),
            f_obs("BLOCKED", 'P', 'R'),
            f_obs("UNSTABLE", 'P', 'P'),
        ],
        vec![('R', 'R'), ('P', 'P')],
    );
    order(
        "optional_fails_after_required_pass_clean",
        vec![f_obs("CLEAN", 'P', 'P')],
        vec![('P', 'P')],
    );
    order(
        "required_finishes_between_the_two_reads",
        vec![f_obs("UNSTABLE", 'P', 'R')],
        vec![('P', 'P')],
    );
    order(
        "lagging_blocked_after_required_pass_beside_optional_failure",
        vec![f_obs("BLOCKED", 'P', 'P'), f_obs("CLEAN", 'P', 'P')],
        vec![('P', 'P'), ('P', 'P')],
    );

    // 2. Admin-token classic protection.
    {
        let label = "admin_token_classic_protection_optional_failure";
        let (_sb, f, h, _) = forge_fixture(false, false);
        seed(
            &f,
            vec![f_obs("BLOCKED", 'R', 'R'), f_obs("CLEAN", 'P', 'P')],
            vec![fp(&h, 'R', 'R', 'F', false), fp(&h, 'P', 'P', 'F', false)],
            Some(fr()),
        );
        f.with_state(|s| {
            s.gates = vec![json!({
                "gates_passed": false,
                "required": [
                    {"context": "ci (ubuntu-latest)"},
                    {"context": "ci (macos-latest)"},
                ],
                "missing": [],
                "checks": [
                    {"name": "ci (ubuntu-latest)", "status": "in_progress", "conclusion": null},
                    {"name": "ci (macos-latest)", "status": "in_progress", "conclusion": null},
                    {"name": "evidence", "status": "completed", "conclusion": "failure"},
                ],
            })]
            .into();
        });
        let (res, waits) = land_poll(&f, 30, 5);
        let landed = res.unwrap_or_else(|e| panic!("{label}: must merge: {e}"));
        assert!(landed["phase"] == "landed" && waits.len() == 1, "{label}");
        f.assert_none(
            &["ci.commit_jobs", "ci.rerun_failed", "pr.update_branch"],
            label,
        );
        f.assert_sent("pr.merge", 1, label);
        assert_check_categories(&landed["evidence"]["checks"], um_ok, &[], ev_opt, label);
    }

    // 3. Persistently BLOCKED PR with only an optional failure stops without recovery.
    {
        let label = "persistently_blocked_optional_only_failure";
        let (_sb, f, h, _) = forge_fixture(false, false);
        seed(
            &f,
            vec![f_obs("BLOCKED", 'P', 'P')],
            vec![fp(&h, 'P', 'P', 'F', true)],
            Some(fr()),
        );
        let (res, waits) = land_poll(&f, 60, 5);
        assert_delivery_refused(
            &res.expect_err(label),
            DeliveryRefusal::RequirementsUnsatisfied,
            label,
        );
        assert_eq!(waits.len(), 4, "{label}: bounded lagging grace then stop");
        f.assert_none(
            &[
                "ci.commit_jobs",
                "ci.rerun_failed",
                "pr.update_branch",
                "pr.merge",
            ],
            label,
        );
        f.assert_step(STOP, label);
        let e = evidence_of(&f);
        assert_contains(
            e["reason"]["value"].as_str().unwrap(),
            &["only optional check(s) failed: Test evidence / evidence"],
            label,
        );
        assert_check_categories(&e["observation"]["checks"], um_ok, &[], ev_opt, label);
    }

    // Reused required-check answer keeps newer status read for check states.
    {
        let label = "a_reused_required_read_is_the_older_one";
        let (_sb, f, h, _) = forge_fixture(false, false);
        seed(
            &f,
            vec![
                obs("BLOCKED", json!([ub('R'), mc('R')])),
                obs("BLOCKED", json!([ub('P'), mc('R')])),
            ],
            vec![fp(&h, 'R', 'R', 'P', true)],
            Some(fr()),
        );
        land_poll(&f, 10, 5)
            .0
            .expect_err("a check that stays pending ends the wait");
        f.assert_sent("pr.required_checks", 1, label);
        let o = evidence_of(&f)["observation"].clone();
        assert_eq!(o["required_checks"]["reused"], true, "{label}: {o}");
        assert_eq!(
            check_names(&o["checks"]["required"]),
            vec![
                ("ci (ubuntu-latest)".into(), "Passed".into()),
                ("ci (macos-latest)".into(), "Pending".into())
            ],
            "{label}: {}",
            o["checks"]
        );
    }

    // Two apps report a check under one name; only app 1 is required.
    for (label, apps) in [
        ("same_name_from_an_optional_app", true),
        ("same_name_with_apps_only_in_the_required_read", false),
    ] {
        let (_sb, f, h, _) = forge_fixture(false, false);
        let rep = |a: u64, c: &str| {
            let mut r = check_run("Test", "CI", "COMPLETED", c);
            if apps {
                r["checkSuite"] = json!({"app": {"databaseId": a}});
            }
            r
        };
        seed(
            &f,
            vec![obs(
                "UNSTABLE",
                json!([rep(1, "SUCCESS"), rep(2, "FAILURE")]),
            )],
            vec![policy_with_nodes(
                &h,
                vec![
                    check_node("Test", Some(1), true, "SUCCESS"),
                    check_node("Test", Some(2), false, "FAILURE"),
                ],
            )],
            Some(rest_classic_policy(&[("Test", Some(1))])),
        );
        let landed = land_poll(&f, 30, 5)
            .0
            .unwrap_or_else(|e| panic!("{label}: must merge: {e}"));
        let ck = &landed["evidence"]["checks"];
        for (cat, a, st) in [("required", 1, "Passed"), ("optional", 2, "Failed")] {
            let es = ck[cat]["items"].as_array().expect("entries");
            assert!(
                es.len() == 1 && es[0]["app_id"] == a && es[0]["state"] == st,
                "{label} {cat}: {ck}"
            );
        }
        f.assert_sent("pr.merge", 1, label);
    }

    // Same disambiguation on a lagging BLOCKED status that names no app.
    for (label, rc) in [
        ("optional_app_failed_on_a_blocked_head", "SUCCESS"),
        ("required_app_failed_on_a_blocked_head", "FAILURE"),
    ] {
        let (_sb, f, h, base) = forge_fixture(false, false);
        f.job(&h, failed(1, 11, CANDIDATE_ERROR));
        f.job(&base, passed(2, 21));
        f.set_after_rerun(failed(1, 12, CANDIDATE_ERROR));
        let ro = |ms: &str| {
            obs(
                ms,
                json!([
                    check_run("Test", "CI", "COMPLETED", rc),
                    cr("Test", "CI", 'F')
                ]),
            )
        };
        seed(
            &f,
            vec![ro("BLOCKED"), ro("UNSTABLE")],
            vec![policy_with_nodes(
                &h,
                vec![
                    check_node("Test", Some(1), true, rc),
                    check_node("Test", Some(2), false, "FAILURE"),
                ],
            )],
            Some(rest_classic_policy(&[("Test", Some(1))])),
        );
        let (res, _) = land_poll(&f, 30, 5);
        if rc == "SUCCESS" {
            res.unwrap_or_else(|e| panic!("{label}: must merge: {e}"));
            f.assert_none(NO_RERUN_OR_UPDATE, label);
            f.assert_sent("pr.merge", 1, label);
        } else {
            assert!(
                res.expect_err(label).to_string().contains("Test"),
                "{label}"
            );
            f.assert_none(&["pr.merge"], label);
        }
    }

    // 4 & 5. Still-failing required or review-owed check beside an optional failure.
    let gating = |label: &str, owed: bool, ms: &str| {
        let (_sb, mut f, h, base) = forge_fixture(false, false);
        if owed {
            f.context.owed_hosted_checks = vec!["CI / clippy".into()];
        }
        f.job(&h, failed(1, 11, CANDIDATE_ERROR));
        f.job(&base, passed(2, 21));
        f.set_after_rerun(failed(1, 12, CANDIDATE_ERROR));
        let (ro, nd) = if owed {
            (
                json!([ub('P'), cl('F'), ev()]),
                vec![
                    cn("ci (ubuntu-latest)", "CI", 'P', true),
                    cn("clippy", "CI", 'F', false),
                    cn("evidence", "Test evidence", 'F', false),
                ],
            )
        } else {
            (
                json!([cl('F'), ev()]),
                vec![
                    cn("clippy", "CI", 'F', true),
                    cn("evidence", "Test evidence", 'F', false),
                ],
            )
        };
        seed(&f, vec![obs(ms, ro)], vec![policy_with_nodes(&h, nd)], None);
        assert_delivery_refused(
            &land_now(&f).expect_err(label),
            DeliveryRefusal::LandingRepairRequeue,
            label,
        );
        f.assert_sent("ci.rerun_failed", 1, label);
        f.assert_none(&["pr.merge", "pr.update_branch"], label);
        f.assert_step(StopForRequeue, label);
        let ck = &evidence_of(&f)["observation"]["checks"];
        if owed {
            assert_check_categories(
                ck,
                &[("ci (ubuntu-latest)", "Passed")],
                &[("clippy", "Failed")],
                ev_opt,
                label,
            );
        } else {
            assert_check_categories(ck, &[("clippy", "Failed")], &[], ev_opt, label);
        }
    };
    gating(
        "still_failing_required_check_beside_optional_failure",
        false,
        "BLOCKED",
    );
    gating(
        "owed_check_failure_beside_optional_BLOCKED",
        true,
        "BLOCKED",
    );
    gating("owed_check_failure_beside_optional_CLEAN", true, "CLEAN");

    // 6. Successful single-rerun recovery beside an optional failure.
    for owed_only in [false, true] {
        let label = pick(
            owed_only,
            "successful_owed_recovery_beside_optional_failure",
            "successful_required_recovery_beside_optional_failure",
        );
        let (_sb, mut f, h, _) = forge_fixture(false, false);
        if owed_only {
            f.context.owed_hosted_checks = vec!["CI / clippy".into()];
        }
        f.job(&h, failed(1, 11, NETWORK_FLAKE));
        f.set_after_rerun(passed(1, 12));
        let pol = |ck: char| {
            policy_with_nodes(
                &h,
                vec![
                    cn("ci (ubuntu-latest)", "CI", 'P', true),
                    cn("clippy", "CI", ck, !owed_only),
                    cn("evidence", "Test evidence", 'F', false),
                ],
            )
        };
        seed(
            &f,
            vec![
                obs(
                    pick(owed_only, "CLEAN", "BLOCKED"),
                    json!([ub('P'), cl('F'), ev()]),
                ),
                obs("UNSTABLE", json!([ub('P'), cl('P'), ev()])),
            ],
            vec![pol('F'), pol('P')],
            None,
        );
        let landed = land_poll(&f, 30, 5)
            .0
            .unwrap_or_else(|e| panic!("{label}: recovery must merge: {e}"));
        assert_eq!(landed["phase"], "landed", "{label}");
        f.assert_sent("ci.rerun_failed", 1, label);
        f.assert_sent("pr.merge", 1, label);
        f.assert_none(&["pr.update_branch"], label);
        assert!(
            landed["evidence"]["check_recovery"]
                .as_array()
                .is_some_and(|a| a.len() == 1),
            "{label}: {landed}"
        );
        let ck = &landed["evidence"]["checks"];
        assert_eq!(ck["state"], "collected", "{label}: {ck}");
        if owed_only {
            assert_check_categories(
                ck,
                &[("ci (ubuntu-latest)", "Passed")],
                &[("clippy", "Passed")],
                ev_opt,
                label,
            );
        } else {
            assert_check_categories(
                ck,
                &[("ci (ubuntu-latest)", "Passed"), ("clippy", "Passed")],
                &[],
                ev_opt,
                label,
            );
        }
    }
}

fn land_with_logical_clock(
    forge: &FakeForge,
    max_wait_seconds: u64,
    poll_interval_seconds: u64,
    on_wait: impl Fn(u64) + 'static,
) -> (Result<Value, OrbitError>, u64) {
    let clock = Rc::new(Cell::new(1_000_000_u64));
    let waited = Rc::new(Cell::new(0_u64));
    let now_clock = Rc::clone(&clock);
    let wait_clock = Rc::clone(&clock);
    let waited_acc = Rc::clone(&waited);
    let input = json!({
        "max_wait_seconds": max_wait_seconds,
        "poll_interval_seconds": poll_interval_seconds,
    });
    let outcome = with_prerequisite_clock(
        move || {
            let current = now_clock.get();
            now_clock.set(current.saturating_add(1));
            current
        },
        |_, _| {},
        || {
            with_vcs_retry_wait(
                move |dur| {
                    let ms = u64::try_from(dur.as_millis()).unwrap_or(u64::MAX);
                    wait_clock.set(wait_clock.get().saturating_add(ms));
                    let total = waited_acc.get().saturating_add(ms);
                    waited_acc.set(total);
                    on_wait(total / 1000);
                },
                || land_with(forge, input),
            )
        },
    );
    (outcome, waited.get() / 1000)
}

fn an_unattributed_classification_failed_rerun_recovers_under_same_reservation() {
    let secret = "super-secret-class-token-987654";
    let padding = "y".repeat(700);
    let raw_error =
        format!("gh run rerun failed: Authorization: Bearer {secret}\nHTTP 503 {padding}");
    let assert_recorded_failure = |forge: &FakeForge, expected_attempts: &[u32], label: &str| {
        let notes = forge.history_notes("ci_check_rerun_send_failed");
        assert_eq!(notes.len(), expected_attempts.len(), "{label}: {notes:?}");
        for (note, attempt) in notes.iter().zip(expected_attempts) {
            assert_eq!(
                note["attempt"].as_u64(),
                Some(u64::from(*attempt)),
                "{label}: {note}"
            );
            assert_eq!(note["run_id"].as_u64(), Some(1), "{label}: {note}");
            assert_eq!(note["run_attempt"].as_u64(), Some(1), "{label}: {note}");
            assert_eq!(note["pr_number"].as_u64(), Some(42), "{label}: {note}");
            let err = note["error"].as_str().expect("redacted error text");
            assert!(!err.contains(secret), "{label}: secret leaked: {err}");
            assert!(err.len() <= 512, "{label}: unbounded error: {err}");
        }
    };

    // 1a. Failed classification rerun request that DID start and passed.
    {
        let label = "unattributed_failed_request_started_and_passed";
        let (_sb, forge, head, base) = forge_fixture(true, false);
        let forge = Rc::new(forge);
        forge.job(&head, failed(1, 11, CANDIDATE_ERROR));
        forge.job(&base, passed(2, 21));
        forge.with_state(|s| {
            s.rerun_replies.push_back(Err(raw_error.clone()));
            s.job_times.insert(11, (at("14:00"), at("14:01")));
        });
        let observer = Rc::clone(&forge);
        let head_copy = head.clone();
        let (outcome, _waited) = land_with_logical_clock(forge.as_ref(), 300, 15, move |secs| {
            if secs == 15 {
                observer.with_state(|s| {
                    let mut started = passed(1, 12);
                    started.run_attempt = 2;
                    started.event = "pull_request";
                    s.job_times.insert(12, (at("14:02"), at("14:03")));
                    s.jobs.insert(head_copy.clone(), started);
                });
            }
        });
        assert_landed(outcome, label);
        forge.assert_sent("ci.rerun_failed", 1, label);
        let reservations = forge
            .history
            .lock()
            .unwrap()
            .iter()
            .filter_map(CiRerunPlan::from_reservation_entry)
            .collect::<Vec<_>>();
        assert_eq!(reservations.len(), 1, "{label}");
        assert_eq!(
            reservations[0].roots[0].classification, "unattributed",
            "{label}: must exercise the unattributed classification path"
        );
        assert_eq!(forge.history_count("ci_check_rerun"), 0, "{label}");
        assert_recorded_failure(&forge, &[1], label);
    }

    // 1b. Failed classification rerun request that DID start and failed again at attempt 2:
    // attributes candidate on the advanced attempt without sending again.
    {
        let label = "unattributed_failed_request_started_and_failed_at_attempt_2";
        let (_sb, forge, head, base) = forge_fixture(true, false);
        let forge = Rc::new(forge);
        forge.job(&head, failed(1, 11, CANDIDATE_ERROR));
        forge.job(&base, passed(2, 21));
        forge.with_state(|s| {
            s.rerun_replies.push_back(Err(raw_error.clone()));
            s.job_times.insert(11, (at("14:00"), at("14:01")));
        });
        let observer = Rc::clone(&forge);
        let head_copy = head.clone();
        let (outcome, _waited) = land_with_logical_clock(forge.as_ref(), 300, 15, move |secs| {
            if secs == 15 {
                observer.with_state(|s| {
                    let mut started = failed(1, 12, CANDIDATE_ERROR);
                    started.run_attempt = 2;
                    started.event = "pull_request";
                    s.job_times.insert(12, (at("14:02"), at("14:03")));
                    s.jobs.insert(head_copy.clone(), started);
                });
            }
        });
        outcome.expect_err(label);
        forge.assert_sent("ci.rerun_failed", 1, label);
        forge.assert_step(StopForRequeue, label);
        forge.assert_reason(label, &["classified `candidate`"]);
        let reservations = forge
            .history
            .lock()
            .unwrap()
            .iter()
            .filter_map(CiRerunPlan::from_reservation_entry)
            .collect::<Vec<_>>();
        assert_eq!(reservations.len(), 1, "{label}");
        assert_eq!(
            reservations[0].roots[0].classification, "unattributed",
            "{label}: must exercise the unattributed classification path"
        );
        assert_recorded_failure(&forge, &[1], label);
    }

    // 2. Failed classification rerun request that did NOT start: waits the
    // delay without attributing attempt 1, retries once under the same
    // reservation, and lands when attempt 2 passes.
    {
        let label = "unattributed_failed_request_did_not_start_retries_once";
        let (_sb, forge, head, base) = forge_fixture(true, false);
        let forge = Rc::new(forge);
        forge.job(&head, failed(1, 11, CANDIDATE_ERROR));
        forge.job(&base, passed(2, 21));
        forge.set_after_rerun(passed(1, 12));
        forge.with_state(|s| {
            s.rerun_replies.push_back(Err(raw_error.clone()));
            s.job_times.insert(11, (at("14:00"), at("14:01")));
        });
        let observer = Rc::clone(&forge);
        let (outcome, waited) = land_with_logical_clock(forge.as_ref(), 300, 15, move |secs| {
            if secs < 60 {
                observer.assert_sent("ci.rerun_failed", 1, "must wait before resending");
            }
        });
        assert_landed(outcome, label);
        assert!(
            waited >= 60,
            "{label}: expected delay before retry, got {waited}s"
        );
        forge.assert_sent("ci.rerun_failed", 2, label);
        let reservations = forge
            .history
            .lock()
            .unwrap()
            .iter()
            .filter_map(CiRerunPlan::from_reservation_entry)
            .collect::<Vec<_>>();
        assert_eq!(reservations.len(), 1, "{label}");
        assert_eq!(
            reservations[0].roots[0].classification, "unattributed",
            "{label}: must exercise the unattributed classification path"
        );
        assert_eq!(forge.history_count("ci_check_rerun"), 1, "{label}");
        assert_recorded_failure(&forge, &[1], label);
    }

    // 3. Two failed classification rerun requests while attempt 1 stays
    // completed: observes the delay after the final request, then stops as
    // unknown outcome without blaming the candidate or the base.
    {
        let label = "unattributed_two_failed_requests_stop_unknown_after_observation";
        let (_sb, forge, head, base) = forge_fixture(true, false);
        forge.job(&head, failed(1, 11, CANDIDATE_ERROR));
        forge.job(&base, passed(2, 21));
        forge.with_state(|s| {
            s.rerun_replies.push_back(Err(raw_error.clone()));
            s.rerun_replies
                .push_back(Err(format!("gh run rerun second failure: Bearer {secret}")));
            s.job_times.insert(11, (at("14:00"), at("14:01")));
        });
        let (outcome, waited) = land_with_logical_clock(&forge, 3600, 15, |_| {});
        let err = outcome.expect_err(label);
        assert!(
            (120..3600).contains(&waited),
            "{label}: must observe after both requests before stopping (waited {waited}s)"
        );
        forge.assert_sent("ci.rerun_failed", 2, label);
        forge.assert_none(NO_MERGE_OR_UPDATE, label);
        forge.assert_step(STOP, label);
        let reservations = forge
            .history
            .lock()
            .unwrap()
            .iter()
            .filter_map(CiRerunPlan::from_reservation_entry)
            .collect::<Vec<_>>();
        assert_eq!(reservations.len(), 1, "{label}");
        assert_eq!(
            reservations[0].roots[0].classification, "unattributed",
            "{label}: must exercise the unattributed classification path"
        );
        assert_eq!(forge.history_count("ci_check_rerun"), 0, "{label}");
        assert_recorded_failure(&forge, &[1, 2], label);
        let reason = forge.stop_reason();
        assert_contains(
            &reason,
            &[
                "rerun",
                "run 1",
                "attempt 1",
                "unknown outcome",
                "then retry the landing",
                "may have started",
                "next step",
                "gh run rerun second failure",
            ],
            label,
        );
        assert!(
            !reason.to_ascii_lowercase().contains("base"),
            "{label}: stop reason must not mention the base: {reason}"
        );
        assert!(!reason.contains(secret), "{label}: secret leaked: {reason}");
        assert!(
            !err.to_string().to_ascii_lowercase().contains("base"),
            "{label}: error must not mention the base: {err}"
        );
    }
}

fn a_failed_rerun_request_records_error_and_settles_without_blaming_base() {
    let secret = "super-secret-rerun-token-123456";
    let padding = "x".repeat(700);
    let raw_error =
        format!("gh run rerun failed: Authorization: Bearer {secret}\nHTTP 502 {padding}");
    let assert_recorded_failure = |forge: &FakeForge, expected_attempts: &[u32], label: &str| {
        let notes = forge.history_notes("ci_check_rerun_send_failed");
        assert_eq!(notes.len(), expected_attempts.len(), "{label}: {notes:?}");
        for (note, attempt) in notes.iter().zip(expected_attempts) {
            assert_eq!(
                note["attempt"].as_u64(),
                Some(u64::from(*attempt)),
                "{label}: {note}"
            );
            assert_eq!(note["run_id"].as_u64(), Some(1), "{label}: {note}");
            assert_eq!(note["run_attempt"].as_u64(), Some(1), "{label}: {note}");
            assert_eq!(note["pr_number"].as_u64(), Some(42), "{label}: {note}");
            let err = note["error"].as_str().expect("redacted error text");
            assert!(
                !err.contains(secret),
                "{label}: secret leaked in recorded error: {err}"
            );
            assert!(
                err.len() <= 512,
                "{label}: recorded error exceeded bound ({} bytes): {err}",
                err.len()
            );
            assert!(
                err.contains("gh run rerun failed"),
                "{label}: error header missing: {err}"
            );
        }
    };

    // 1a. Failed request that DID start the rerun (attempt rises to 2 and passes).
    {
        let label = "failed_request_started_and_passed";
        let (_sb, forge, head, _) = forge_fixture(true, false);
        let forge = Rc::new(forge);
        forge.job(&head, failed(1, 11, NETWORK_FLAKE));
        forge.with_state(|s| {
            s.rerun_replies.push_back(Err(raw_error.clone()));
            s.job_times.insert(11, (at("14:00"), at("14:01")));
        });
        let observer = Rc::clone(&forge);
        let head_copy = head.clone();
        let (outcome, _waited) = land_with_logical_clock(forge.as_ref(), 300, 15, move |secs| {
            if secs == 15 {
                observer.with_state(|s| {
                    let mut started = passed(1, 12);
                    started.run_attempt = 2;
                    started.event = "pull_request";
                    s.job_times.insert(12, (at("14:02"), at("14:03")));
                    s.jobs.insert(head_copy.clone(), started);
                });
            }
        });
        assert_landed(outcome, label);
        forge.assert_sent("ci.rerun_failed", 1, label);
        assert_eq!(forge.history_count("ci_check_rerun_reserved"), 1, "{label}");
        assert_eq!(forge.history_count("ci_check_rerun"), 0, "{label}");
        assert_recorded_failure(&forge, &[1], label);
    }

    // 1b. Failed request that DID start the rerun (attempt rises to 2 and fails again):
    // even past the retry wait, the higher attempt prevents any resend.
    {
        let label = "failed_request_started_and_failed_at_attempt_2";
        let (_sb, forge, head, base) = forge_fixture(true, false);
        let forge = Rc::new(forge);
        forge.job(&head, failed(1, 11, UNTOUCHED_TEST_FAILURE));
        forge.job(&base, passed(2, 21));
        set_times(&forge, &[(11, "14:00", "14:01"), (21, "14:02", "14:03")]);
        forge.with_state(|s| {
            s.rerun_replies.push_back(Err(raw_error.clone()));
        });
        let observer = Rc::clone(&forge);
        let head_copy = head.clone();
        let (outcome, _waited) = land_with_logical_clock(forge.as_ref(), 90, 30, move |secs| {
            if secs == 30 {
                observer.with_state(|s| {
                    let mut started = failed(1, 12, UNTOUCHED_TEST_FAILURE);
                    started.run_attempt = 2;
                    started.event = "pull_request";
                    s.job_times.insert(12, (at("14:04"), at("14:05")));
                    s.jobs.insert(head_copy.clone(), started);
                });
            }
        });
        outcome.expect_err(label);
        forge.assert_sent("ci.rerun_failed", 1, label);
        assert_eq!(forge.history_count("ci_check_rerun_reserved"), 1, "{label}");
        assert_recorded_failure(&forge, &[1], label);
    }

    // 2. Failed request that did NOT start: stays completed at attempt 1,
    // waits the short window without resending, then sends exactly once more
    // within the same reservation and budget and lands.
    {
        let label = "failed_request_did_not_start_retries_once";
        let (_sb, forge, head, _) = forge_fixture(true, false);
        let forge = Rc::new(forge);
        forge.job(&head, failed(1, 11, NETWORK_FLAKE));
        forge.set_after_rerun(passed(1, 12));
        forge.with_state(|s| {
            s.rerun_replies.push_back(Err(raw_error.clone()));
            s.job_times.insert(11, (at("14:00"), at("14:01")));
        });
        let observer = Rc::clone(&forge);
        let (outcome, waited) = land_with_logical_clock(forge.as_ref(), 300, 15, move |secs| {
            if secs < 60 {
                observer.assert_sent("ci.rerun_failed", 1, "must wait before resending");
            }
        });
        assert_landed(outcome, label);
        assert!(
            waited >= 60,
            "{label}: expected short wait before retry, got {waited}s"
        );
        forge.assert_sent("ci.rerun_failed", 2, label);
        assert_eq!(
            forge.history_count("ci_check_rerun_reserved"),
            1,
            "{label}: retry spends no further budget"
        );
        assert_eq!(forge.history_count("ci_check_rerun"), 1, "{label}");
        assert_recorded_failure(&forge, &[1], label);
    }

    // The second request can start the run even though its reply is lost.
    {
        let label = "second_failed_request_started_and_passed";
        let (_sb, forge, head, _) = forge_fixture(true, false);
        let forge = Rc::new(forge);
        forge.job(&head, failed(1, 11, NETWORK_FLAKE));
        forge.with_state(|s| {
            s.rerun_replies.push_back(Err(raw_error.clone()));
            s.rerun_replies.push_back(Err(raw_error.clone()));
            s.job_times.insert(11, (at("14:00"), at("14:01")));
        });
        let observer = Rc::clone(&forge);
        let head_copy = head.clone();
        let (outcome, waited) = land_with_logical_clock(forge.as_ref(), 300, 15, move |secs| {
            if secs == 75 {
                observer.assert_sent("ci.rerun_failed", 2, label);
                observer.with_state(|s| {
                    let mut started = passed(1, 12);
                    started.run_attempt = 2;
                    started.event = "pull_request";
                    s.job_times.insert(12, (at("14:02"), at("14:03")));
                    s.jobs.insert(head_copy.clone(), started);
                });
            }
        });
        assert_landed(outcome, label);
        assert!(waited >= 75, "{label}: {waited}");
        forge.assert_sent("ci.rerun_failed", 2, label);
        assert_recorded_failure(&forge, &[1, 2], label);
    }

    // The provider adapter can refuse before running gh. The recorded errors
    // must never be described as two requests known to have been sent.
    {
        let label = "pre_send_refusals";
        let (_sb, forge, head, _) = forge_fixture(true, false);
        forge.job(&head, failed(1, 11, NETWORK_FLAKE));
        forge.with_state(|s| {
            s.rerun_replies
                .push_back(Err("CI retry authorization changed before send".into()));
            s.rerun_replies
                .push_back(Err("CI retry authorization changed before send".into()));
            s.job_times.insert(11, (at("14:00"), at("14:01")));
        });
        let (outcome, _) = land_with_logical_clock(&forge, 300, 15, |_| {});
        outcome.expect_err(label);
        let reason = forge.stop_reason();
        assert_contains(
            &reason,
            &["attempts to send", "refusal may have prevented a request"],
            label,
        );
        assert!(!reason.contains("after 2 requests"), "{reason}");
    }

    // A process loss after the second call but before its outcome is durable
    // must leave the pre-send claim in place across a new landing.
    {
        let label = "crash_after_second_send";
        let (_sb, forge, head, _) = forge_fixture(true, false);
        forge.job(&head, failed(1, 11, NETWORK_FLAKE));
        forge.with_state(|s| {
            s.rerun_replies.push_back(Err(raw_error.clone()));
            s.rerun_replies.push_back(Err(raw_error.clone()));
            s.fail_second_rerun_history = true;
            s.job_times.insert(11, (at("14:00"), at("14:01")));
        });
        let (first, _) = land_with_logical_clock(&forge, 300, 15, |_| {});
        first.expect_err(label);
        forge.assert_sent("ci.rerun_failed", 2, label);
        assert_eq!(forge.history_count("ci_check_rerun_send_failed"), 1);
        assert_eq!(forge.history_count("ci_check_rerun_second_send"), 1);
        let (resumed, _) = land_with_logical_clock(&forge, 300, 15, |_| {});
        resumed.expect_err(label);
        forge.assert_sent("ci.rerun_failed", 2, label);
        assert_contains(
            &forge.stop_reason(),
            &[
                "unknown outcome",
                "GitHub",
                "start the failed jobs again",
                "then retry the landing",
            ],
            label,
        );
    }

    // Two unanswered requests remain unknown after the observation window.
    {
        let label = "two_failed_rerun_requests_stop_unknown_after_observation";
        let (_sb, forge, head, _) = forge_fixture(true, false);
        forge.job(&head, failed(1, 11, NETWORK_FLAKE));
        forge.with_state(|s| {
            s.rerun_replies.push_back(Err(raw_error.clone()));
            s.rerun_replies
                .push_back(Err(format!("gh run rerun second failure: Bearer {secret}")));
            s.job_times.insert(11, (at("14:00"), at("14:01")));
        });
        let (outcome, waited) = land_with_logical_clock(&forge, 3600, 15, |_| {});
        let err = outcome.expect_err(label);
        assert!(
            (120..3600).contains(&waited),
            "{label}: must observe after the second request before stopping (waited {waited}s)"
        );
        forge.assert_sent("ci.rerun_failed", 2, label);
        forge.assert_none(NO_MERGE_OR_UPDATE, label);
        forge.assert_step(STOP, label);
        assert_eq!(
            forge.history_count("ci_check_rerun_reserved"),
            1,
            "{label}: no further budget spent"
        );
        assert_eq!(forge.history_count("ci_check_rerun"), 0, "{label}");
        let notes = forge.history_notes("ci_check_rerun_send_failed");
        assert_eq!(notes.len(), 2, "{label}: {notes:?}");
        for (note, attempt) in notes.iter().zip([1_u64, 2_u64]) {
            assert_eq!(note["attempt"].as_u64(), Some(attempt), "{label}: {note}");
            let msg = note["error"].as_str().unwrap();
            assert!(!msg.contains(secret), "{label}: secret leaked: {msg}");
            assert!(msg.len() <= 512, "{label}: unbounded error: {msg}");
        }
        let reason = forge.stop_reason();
        assert_contains(
            &reason,
            &[
                "rerun",
                "run 1",
                "attempt 1",
                "unknown outcome",
                "then retry the landing",
                "may have started",
                "next step",
                "gh run rerun second failure",
            ],
            label,
        );
        assert!(
            !reason.to_ascii_lowercase().contains("base"),
            "{label}: stop reason must not mention the base: {reason}"
        );
        assert!(
            !reason.contains(secret),
            "{label}: secret leaked in stop: {reason}"
        );
        assert!(
            !err.to_string().to_ascii_lowercase().contains("base"),
            "{label}: error must not mention the base: {err}"
        );
        // Follow the operator guidance: GitHub starts a new attempt, which
        // passes before the landing is retried.
        forge.with_state(|s| {
            let mut manually_rerun = passed(1, 12);
            manually_rerun.run_attempt = 2;
            manually_rerun.event = "pull_request";
            s.job_times.insert(12, (at("14:02"), at("14:03")));
            s.jobs.insert(head.clone(), manually_rerun);
        });
        assert_landed(land_now(&forge), "manual GitHub rerun then retry landing");
        forge.assert_sent("ci.rerun_failed", 2, label);
    }

    // A landing deadline expiring during the post-second-send observation
    // window must hold as a CI rerun wait with unknown outcome and GitHub
    // inspection guidance, never blaming the base.
    {
        let label = "deadline_expires_during_post_second_send_observation";
        let (_sb, forge, head, _) = forge_fixture(true, false);
        forge.job(&head, failed(1, 11, NETWORK_FLAKE));
        forge.with_state(|s| {
            s.rerun_replies.push_back(Err(raw_error.clone()));
            s.rerun_replies
                .push_back(Err(format!("gh run rerun second failure: Bearer {secret}")));
            s.job_times.insert(11, (at("14:00"), at("14:01")));
        });
        let (outcome, waited) = land_with_logical_clock(&forge, 90, 15, |_| {});
        let err = outcome.expect_err(label);
        assert_eq!(waited, 90, "{label}: waited");
        assert_delivery_refused(&err, DeliveryRefusal::CandidateRerunPending, label);
        assert_eq!(
            evidence_of(&forge)["waiting_gate"],
            "candidate_rerun_pending",
            "{label}: must wait on the candidate rerun gate"
        );
        assert_eq!(
            forge.history_count(LANDING_WAITING_FOR_BASE_EVENT),
            0,
            "{label}: must not record a base wait"
        );
        forge.assert_sent("ci.rerun_failed", 2, label);
        forge.assert_none(NO_MERGE_OR_UPDATE, label);
        assert_eq!(forge.history_count("ci_check_rerun_reserved"), 1, "{label}");
        assert_eq!(
            forge.history_count("ci_check_rerun_second_send"),
            1,
            "{label}"
        );
        assert_eq!(forge.history_count("ci_check_rerun"), 0, "{label}");
        assert_eq!(
            forge.history_count("ci_check_rerun_send_failed"),
            2,
            "{label}"
        );
        let reason = forge.stop_reason();
        forge.assert_reason(
            label,
            &[
                "waiting for a requested CI rerun after 90s",
                "CI retry outcome is unknown",
                "observing for",
                "without resending",
                "GitHub",
                "start the failed jobs again",
                "then retry the landing",
            ],
        );
        assert!(
            !reason.to_ascii_lowercase().contains("base"),
            "{label}: timeout reason must not mention the base: {reason}"
        );
        assert!(
            !err.to_string().to_ascii_lowercase().contains("base"),
            "{label}: timeout error must not mention the base: {err}"
        );
        assert!(
            !reason.contains(secret),
            "{label}: secret leaked in timeout reason: {reason}"
        );
    }
}

fn review_owed_checks_are_judged_on_the_newest_read() {
    let ci_ok = || check_run("ci", "CI", "COMPLETED", "SUCCESS");
    let owed_chk = |st: &str, conc: &str| check_run("review-check", "CI", st, conc);
    let pol = |head: &str, owed_st: &str, owed_conc: &str| {
        policy_with_nodes(
            head,
            vec![
                check_node_wf("ci", "CI", "COMPLETED", "SUCCESS", true),
                check_node_wf("review-check", "CI", owed_st, owed_conc, false),
            ],
        )
    };
    let setup = || {
        let (sb, mut f, head, _) = forge_fixture(false, false);
        f.context.owed_hosted_checks = vec!["CI / review-check".into()];
        f.with_state(|s| s.rest_policy = Some(rest_classic_policy(&[("ci", None)])));
        (sb, f, head)
    };

    // 1. Happy path: no disagreement -> same read counts (1 status + 1 confirming, 2 GraphQL).
    {
        let label = "agreed_pass_same_read_count";
        let (_sb, f, head) = setup();
        let ok = obs("CLEAN", json!([ci_ok(), owed_chk("COMPLETED", "SUCCESS")]));
        let p = pol(&head, "COMPLETED", "SUCCESS");
        f.with_state(|s| {
            s.observations = vec![ok].into();
            s.policies = vec![p.clone(), p].into();
        });
        let (res, waits) = land_poll(&f, 30, 5);
        assert_landed(res, label);
        assert!(waits.is_empty(), "{label}: no extra wait");
        f.assert_sent("pr.status", 2, label);
        assert_eq!(
            f.state.lock().unwrap().required_graphql_reads,
            2,
            "{label}: same GraphQL reads (verdict + base guard)"
        );
        f.assert_sent("pr.merge", 1, label);
    }

    // 2. Read 1 passed, Read 2 failed -> stops immediately, no merge.
    {
        let label = "read_two_failure_stops";
        let (_sb, f, head) = setup();
        f.with_state(|s| {
            s.observations = vec![obs(
                "CLEAN",
                json!([ci_ok(), owed_chk("COMPLETED", "SUCCESS")]),
            )]
            .into();
            s.policies = vec![pol(&head, "COMPLETED", "FAILURE")].into();
        });
        let err = land_poll(&f, 30, 5).0.expect_err(label).to_string();
        assert!(
            err.contains("hosted check 'CI / review-check' failed"),
            "{label}: {err}"
        );
        f.assert_none(&["pr.merge"], label);
    }

    // 3. Reads 1 and 2 passed, final pre-merge Read 3 failed -> stops immediately, no merge.
    {
        let label = "final_read_failure_stops";
        let (_sb, f, head) = setup();
        f.with_state(|s| {
            s.observations = vec![obs(
                "CLEAN",
                json!([ci_ok(), owed_chk("COMPLETED", "SUCCESS")]),
            )]
            .into();
            s.policies = vec![
                pol(&head, "COMPLETED", "SUCCESS"),
                pol(&head, "COMPLETED", "FAILURE"),
            ]
            .into();
        });
        let err = land_poll(&f, 30, 5).0.expect_err(label).to_string();
        assert!(
            err.contains("hosted check 'CI / review-check' failed"),
            "{label}: {err}"
        );
        f.assert_none(&["pr.merge"], label);
    }

    // 4. Reads 1 and 2 passed, final pre-merge Read 3 disagrees (pending):
    // waits, re-reads, then merges.
    {
        let label = "final_read_disagreement_rereads_then_merges";
        let (_sb, f, head) = setup();
        let ok_obs = obs("CLEAN", json!([ci_ok(), owed_chk("COMPLETED", "SUCCESS")]));
        let ok_pol = pol(&head, "COMPLETED", "SUCCESS");
        let pend_pol = pol(&head, "IN_PROGRESS", "");
        f.with_state(|s| {
            s.observations = vec![ok_obs].into();
            s.policies = vec![ok_pol.clone(), pend_pol, ok_pol.clone(), ok_pol].into();
        });
        let (res, waits) = land_poll(&f, 30, 5);
        assert_landed(res, label);
        assert_eq!(waits.len(), 1, "{label}: one re-read wait");
        f.assert_sent("pr.status", 3, label);
        assert_eq!(
            f.state.lock().unwrap().required_graphql_reads,
            4,
            "{label}: 2 GraphQL reads per poll"
        );
        f.assert_sent("pr.merge", 1, label);
    }

    // 5. Read 1 failed, Read 2 passed: disagrees, does not merge on first poll;
    // re-reads then merges.
    {
        let label = "read_one_failure_read_two_pass_disagrees_then_merges";
        let (_sb, f, head) = setup();
        let fail_obs = obs("CLEAN", json!([ci_ok(), owed_chk("COMPLETED", "FAILURE")]));
        let ok_obs = obs("CLEAN", json!([ci_ok(), owed_chk("COMPLETED", "SUCCESS")]));
        let ok_pol = pol(&head, "COMPLETED", "SUCCESS");
        f.with_state(|s| {
            s.observations = vec![fail_obs, ok_obs].into();
            s.policies = vec![ok_pol].into();
        });
        let (res, waits) = land_poll(&f, 30, 5);
        assert_landed(res, label);
        assert_eq!(waits.len(), 1, "{label}: one re-read wait");
        f.assert_sent("pr.status", 3, label);
        assert_eq!(
            f.state.lock().unwrap().required_graphql_reads,
            3,
            "{label}: poll 1 verdict + poll 2 verdict & base guard"
        );
        f.assert_sent("pr.merge", 1, label);
    }
}

/// A poll that fetches no required checks is judged on its own status: the
/// earlier BLOCKED poll's failing answer for the same head is not newer.
fn a_pending_poll_does_not_reuse_an_earlier_polls_owed_check_failure() {
    for (merge_state, status, conclusion) in [
        ("PENDING", "COMPLETED", "SUCCESS"),
        ("UNKNOWN", "IN_PROGRESS", ""),
    ] {
        let (_sb, forge, head, _) = forge_fixture(true, false);
        forge.job(&head, failed(1, 11, NETWORK_FLAKE));
        forge.set_after_rerun(passed(1, 12));
        let second = json!([check_run("clippy", "CI", status, conclusion)]);
        forge.with_state(|s| {
            s.merge_states = ["BLOCKED", merge_state, "CLEAN"].into();
            // Only the second poll overrides what the forge's job reports.
            s.observations = [json!({}), json!({"statusCheckRollup": second}), json!({})].into();
            s.job_times.insert(11, (at("14:00"), at("14:01")));
        });
        assert_landed(land_poll(&forge, 30, 5).0, merge_state);
        forge.assert_sent("ci.rerun_failed", 1, merge_state);
        forge.assert_sent("pr.merge", 1, merge_state);
        assert!(!forge.steps().iter().any(is_stop), "{merge_state}");
    }
}
