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
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tempfile::{TempDir, tempdir};

use crate::git_fixture::LocalIntegration;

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

/// The task a landing reads its holds from: under review, with none.
fn unheld_task() -> Task {
    crate::pr_landing::host::task(TaskStatus::Review)
}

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
        fn get_task(&self, _: &str) -> Result<Task, OrbitError> {
            Ok(unheld_task())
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
                    let v = json!({
                        "plan": CiRerunPlan {
                            schema_version: 1,
                            repository: c.repository.clone(),
                            repository_id: 1,
                            pr_number: "42".into(),
                            head_sha: s.head.clone(),
                            head_branch: c.source_branch.clone(),
                            base_branch: c.base_branch.clone(),
                            accepted_base: c.base.commit.clone(),
                            run_id: job.run_id,
                            run_attempt: job.run_attempt,
                            workflow_id: 1,
                            roots: serde_json::from_value(input["roots"].clone()).unwrap(),
                            failed_jobs: vec![json!({
                                "id": job.job_id,
                                "name": "clippy",
                                "started_at": "2026-10-26T14:00:00Z",
                                "completed_at": "2026-10-26T14:01:00Z",
                            })],
                            authentication: json!({}),
                        },
                    });
                    Ok(v)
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
                    let (status, conc) = match s.jobs.get(&s.head).map(|j| j.conclusion) {
                        None if s.queued_rerun => ("COMPLETED", "FAILURE"),
                        None => ("IN_PROGRESS", ""),
                        Some("success") => ("COMPLETED", "SUCCESS"),
                        Some(_) => ("COMPLETED", "FAILURE"),
                    };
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
                    let mut pr = json!({
                        "number":42,
                        "url":"https://github.com/owner/repository/pull/42",
                        "state":pick(s.merged,"MERGED","OPEN"),
                        "headRefName":c.source_branch,
                        "baseRefName":c.base_branch,
                        "headRefOid":s.head,
                        "mergeStateStatus":ms,
                        "reviewDecision":s.review_decision.unwrap_or(""),
                        "mergeCommit": s.merged.then(|| json!({
                            "oid": s.merge_commit.as_deref().unwrap_or("provider-merge"),
                        })),
                        "statusCheckRollup":rollup,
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
                        return Err(OrbitError::PrivateVcs(Box::new(
                            orbit_common::PrivateVcsFailure {
                                operation: "pr.required_checks".into(),
                                class: orbit_common::PrivateVcsFailureClass::TransientObservation,
                                message: "gh: Something went wrong while executing your query"
                                    .into(),
                                read_throttle: None,
                            },
                        )));
                    }
                    if !s.policies.is_empty() {
                        let moved = s.base_moved;
                        return pop_or_auth(&mut s.policies).map(|policy| {
                            let policy = mirror_rollup(policy, &s.last_rollup);
                            report_base(policy, &c.base_branch, moved)
                        });
                    }
                    let rollup_clippy = s.last_rollup.as_array().and_then(|items| {
                        items.iter().find(|item| {
                            item.get("name").and_then(Value::as_str) == Some("clippy")
                        })
                    });
                    let (st, conc) = if let Some(entry) = rollup_clippy {
                        (
                            entry
                                .get("status")
                                .and_then(Value::as_str)
                                .unwrap_or("COMPLETED"),
                            entry
                                .get("conclusion")
                                .and_then(Value::as_str)
                                .unwrap_or_default(),
                        )
                    } else {
                        match s.jobs.get(&s.head).map(|j| j.conclusion) {
                            None if s.queued_rerun => ("COMPLETED", "FAILURE"),
                            None => ("IN_PROGRESS", ""),
                            Some("success") => ("COMPLETED", "SUCCESS"),
                            Some(_) => ("COMPLETED", "FAILURE"),
                        }
                    };
                    let mut policy = pending_policy(&s.head, st, true);
                    policy_first(&mut policy)["conclusion"] = json!(conc);
                    if s.aggregate.is_some() {
                        policy_nodes(&mut policy).as_array_mut().unwrap().push(json!({
                            "__typename":"CheckRun",
                            "name":"CodeQL",
                            "status":"COMPLETED",
                            "conclusion":"FAILURE",
                            "isRequired":true,
                            "databaseId":7001,
                            "checkSuite":{"app":{"databaseId":57789},"workflowRun":null},
                        }));
                    }
                    if s.extra_unanswered_check {
                        policy_nodes(&mut policy).as_array_mut().unwrap().push(json!({
                            "__typename":"CheckRun",
                            "name":"optional",
                            "status":"COMPLETED",
                            "conclusion":"FAILURE",
                            "isRequired":false,
                            "checkSuite":{"workflowRun":{"workflow":{"name":"Extra"}}},
                        }));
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
                    let ann = json!({
                        "path":path,
                        "start_line":1,
                        "end_line":1,
                        "blob_href": format!(
                            "https://github.com/owner/repository/blob/{}/{path}",
                            s.head,
                        ),
                        "annotation_level":"failure",
                        "title":"Uncontrolled data used in path expression",
                        "message":"This path depends on a user-provided value.",
                    });
                    let v = json!({
                        "repository":"owner/repository",
                        "pr":42,
                        "head_sha":s.head,
                        "check_run": {
                            "id": 7001,
                            "name": "CodeQL",
                            "app_id": 57789,
                            "conclusion": "failure",
                            "annotations_count": 1,
                        },
                        "annotations":[ann],
                    });
                    Ok(v)
                }
                "ci.commit_check_runs" => {
                    let commit = input["commit"].as_str().unwrap();
                    let (status, conclusion) = match s.jobs.get(commit).map(|j| j.conclusion) {
                        None if s.queued_rerun => ("completed", Some("failure")),
                        None => ("in_progress", None),
                        Some(conc) => ("completed", Some(conc)),
                    };
                    let mut runs = vec![json!({
                        "id": 1,
                        "name": "clippy",
                        "status": status,
                        "conclusion": conclusion,
                        "head_sha": commit,
                    })];
                    if s.aggregate.is_some() {
                        runs.push(json!({
                            "id": 2,
                            "name": "CodeQL",
                            "status": "completed",
                            "conclusion": "failure",
                            "head_sha": commit,
                        }));
                    }
                    Ok(json!({
                        "commit": commit,
                        "total_count": runs.len(),
                        "check_runs": runs,
                    }))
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
                    let jobs: Vec<Value> = s.jobs.iter().filter(|(sha, _)| {
                        match input["base_push_tip"].as_str() {
                            Some(tip) => git(&self.repo, &["merge-base", commit, sha]) == commit
                                && git(&self.repo, &["merge-base", sha, tip]) == **sha,
                            None => *sha == commit,
                        }
                    }).map(|(sha, j)| {
                        let mut v = json!({
                            "run_id":j.run_id,
                            "job_id":j.job_id,
                            "workflow":"CI",
                            "workflow_id":1,
                            "started_at":"2026-10-26T14:00:00Z",
                            "completed_at":"2026-10-26T14:01:00Z",
                            "name":"clippy",
                            "status":"completed",
                            "conclusion":j.conclusion,
                            "failed_step":(j.conclusion=="failure").then_some("Run clippy"),
                            "run_attempt":j.run_attempt,
                            "event":j.event,
                            "pull_requests":[{"number":42}],
                            "pull_request_numbers":[42],
                            "head_sha":sha,
                            "head_branch":c.source_branch,
                            "repository_id":1,
                            "repository":c.repository,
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
                    }).collect();
                    Ok(json!({"commit": commit, "jobs": jobs}))
                }
                "ci.job_log" => {
                    let job_id: u64 = input["job_id"].as_str().unwrap().parse().unwrap();
                    if let Some(rem) = s.log_timeouts.get_mut(&job_id)
                        && *rem > 0
                    {
                        *rem -= 1;
                        let v = json!({
                            "log":"",
                            "fallback_error":"process timed out after 15000ms: gh run view --log",
                        });
                        return Ok(v);
                    }
                    let log = s
                        .jobs
                        .values()
                        .find(|j| j.job_id == job_id)
                        .expect("log")
                        .log;
                    match log {
                        FakeLog::Text(log) => {
                            Ok(json!({"log":log,"truncated":false,"fallback_error":null}))
                        }
                        FakeLog::Unrecovered => {
                            let v = json!({
                                "log":"",
                                "truncated":false,
                                "fallback_error": format!(
                                    "job {job_id} (`clippy`) returned no log text",
                                ),
                            });
                            Ok(v)
                        }
                        FakeLog::Unreadable => Err(OrbitError::Execution(
                            "gh api job logs failed: HTTP 502".into(),
                        )),
                    }
                }
                "ci.rerun_failed" => {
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
                        return Err(OrbitError::PrivateVcs(Box::new(
                            orbit_common::PrivateVcsFailure {
                                operation: "pr.merge_capabilities".into(),
                                class: orbit_common::PrivateVcsFailureClass::TransientObservation,
                                message: "gh: Something went wrong while executing your query"
                                    .into(),
                                read_throttle: None,
                            },
                        )));
                    }
                    let v = json!({
                        "repository": {
                            "name_with_owner": c.repository,
                            "base_branch": c.base_branch,
                            "allow_squash_merge": true,
                            "allow_rebase_merge": false,
                            "allow_merge_commit": false,
                            "allow_auto_merge": false,
                            "requires_linear_history": false,
                        },
                    });
                    Ok(v)
                }
                "pr.merge" => {
                    assert_eq!(input["reviewed_head_sha"], s.head.as_str());
                    if std::mem::take(&mut s.merge_not_sent) {
                        assert_eq!(input["report_merge_not_sent"], true);
                        let diagnostic = concat!(
                            "Put \"https://api.github.com/repos/a/b/pulls/42/merge\": ",
                            "net/http: TLS handshake timeout"
                        );
                        return Ok(json!({"merge_not_sent": diagnostic}));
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
                        let v = json!({
                            "merged":false,
                            "refusal":"merge_in_progress",
                            "stderr":"gh: Merge already in progress (HTTP 405)",
                        });
                        return Ok(v);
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
        fn get_task(&self, _: &str) -> Result<Task, OrbitError> {
            Ok(unheld_task())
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
                PublishIntent { intent_id } => record_intent(intent_id, false),
                ResolveIntent { intent_id, .. } => record_intent(intent_id, true),
                _ => {}
            }
            self.updates.lock().unwrap().push(update.clone());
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
            self.push_history(history_row("system", ev, Some(note.into())));
            Ok(())
        }
    }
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
            owner_distributed_completion_done: false,
            earlier_recorded_pull_requests: Vec::new(),
        },
        steps: Mutex::default(),
        intents: Mutex::default(),
        record_errors: Mutex::default(),
        context_errors: Mutex::default(),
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
    let (_sb, host) = owner_fixture();
    let base = git_rev(&host.repo, "main");
    let candidate = host.context.candidate.candidate.commit.clone();
    host.record_errors
        .lock()
        .unwrap()
        .push_back((is_publish, task_boundary_busy()));

    let held = land(&host).expect_err("the busy boundary stops the first attempt");

    assert!(
        matches!(
            &held,
            OrbitError::DeliveryRefused {
                refusal: DeliveryRefusal::ForgeObservationUnavailable,
                message,
                ..
            } if message.contains("stays in review")
                && message.contains("acquiring task commit boundary")
        ),
        "held, not failed: {held}"
    );
    assert_eq!(
        *host.steps.lock().unwrap(),
        vec![STOP],
        "one stop, no intent"
    );
    assert_eq!(git_rev(&host.repo, "main"), base, "nothing landed");

    land(&host).expect("the retry lands once the boundary is free");

    assert_eq!(git_rev(&host.repo, "main"), candidate);
    let steps = host.steps.lock().unwrap().clone();
    assert_eq!(
        steps
            .iter()
            .filter(|s| matches!(s, PublishIntent { .. }))
            .count(),
        1,
        "{steps:?}"
    );
    assert_eq!(steps.last(), Some(&Complete));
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
    assert!(
        matches!(
            held,
            OrbitError::DeliveryRefused {
                refusal: DeliveryRefusal::ForgeObservationUnavailable,
                message,
                ..
            } if message.contains("stays in review")
        ),
        "held, not failed: {held}"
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
    let (_sb, host) = owner_fixture();
    let base = git_rev(&host.repo, "main");
    host.context_errors
        .lock()
        .unwrap()
        .push_back(task_boundary_busy());

    let held = land(&host).expect_err("the busy boundary stops the context read");

    assert!(
        matches!(&held, OrbitError::DeliveryRefused { message, .. }
            if message.contains("acquiring task commit boundary")),
        "{held}"
    );
    assert!(host.steps.lock().unwrap().is_empty(), "no stop to record");
    assert!(host.intents.lock().unwrap().is_empty(), "no mutation");
    assert_held_then_retry_lands_once(&host, &held, &base);
}

fn a_task_boundary_that_stays_busy_through_the_stop_still_holds_the_landing() {
    let (_sb, host) = owner_fixture();
    let base = git_rev(&host.repo, "main");
    {
        let mut injected = host.record_errors.lock().unwrap();
        injected.push_back((is_publish, task_boundary_busy()));
        injected.push_back((is_stop, task_boundary_busy()));
    }

    let held = land(&host).expect_err("the busy boundary stops the attempt and its stop");

    assert!(
        host.record_errors.lock().unwrap().is_empty(),
        "both injected errors were consumed"
    );
    let message = held.to_string();
    assert!(
        message.contains("no stop or waiting gate was recorded")
            && message.contains("`orbit task retry-handoff`"),
        "the hold names the recovery that exists without a stop: {message}"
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
    let ev_ref = HandoffArtifactRef {
        path: "checkpoint.json".into(),
        sha256: "0".repeat(64),
    };
    ctx.candidate.delivery = HandoffDelivery::NoDiff { evidence: ev_ref };
    let host = StaleEvidenceHost {
        context: ctx,
        steps: Mutex::default(),
        stops: Mutex::default(),
    };

    let err = land(&host).expect_err("stale evidence cannot complete the landing");
    assert!(
        matches!(
            &err,
            OrbitError::DeliveryRefused {
                refusal: DeliveryRefusal::EvidenceStale,
                message,
                ..
            } if message.contains("scope.relations")
                && message.contains("the candidate stays in review")
        ),
        "the landing is held, not a failed run: {err:?}"
    );
    assert_eq!(
        *host.steps.lock().unwrap(),
        vec![STOP],
        "one recorded stop, and no completion"
    );
    assert_eq!(host.stops.lock().unwrap().len(), 1);
}

fn a_mismatched_merged_pr_resolves_the_intent_before_stopping_later_attempts() {
    let secret = format!("ghp_{}", "a".repeat(36));
    let rows = [
        ("headRefName", "another-branch", "head_branch"),
        ("baseRefName", "another-base", "base_branch"),
        ("headRefOid", "another-commit", "head"),
    ];
    for (field, repl, obs_field) in rows {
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

        let err = land(&host).expect_err("a foreign merged identity cannot complete the handoff");
        let updates = host.updates.lock().unwrap().clone();
        assert_eq!(updates.len(), 2, "{field}: resolved intent and Stop");
        assert_eq!(
            updates[0].step,
            ResolveIntent {
                intent_id: id,
                merged: true
            },
            "{field}"
        );
        assert_eq!(updates[1].step, STOP, "{field}: stale evidence");
        let stopped: Value = serde_json::from_str(&updates[1].evidence).unwrap();
        let obs = &stopped["observation"];
        assert_eq!(stopped["kind"], "owner_landing_refusal");
        assert_eq!(obs["required_checks"]["state"], "not_collected");
        assert!(updates[1].observed.is_none());
        let reason = stopped["reason"]["value"].as_str().unwrap();
        assert_contains(reason, &["delivery_evidence_stale", field, repl], field);
        let exp_msg = format!("handoff_land: {reason}");
        assert!(matches!(err, OrbitError::Execution(ref m) if m == &exp_msg));
        let rec: Value = serde_json::from_str(&updates[0].evidence).unwrap();
        assert_eq!(rec["reconciled"], "pull_request_merged");
        assert_eq!(rec["pull_request"], 42);
        assert_eq!(rec["delivery_error"]["value"], reason);
        assert_eq!(rec["provider_state"][obs_field]["value"], repl, "{field}");
        assert_eq!(obs["pr"][obs_field]["value"], repl);
        for u in &updates {
            assert!(!u.evidence.contains("futureField") && !u.evidence.contains(&secret));
        }
        let ctx_now = ReviewGate::handoff_landing_context(&host, "handoff-1").unwrap();
        assert!(ctx_now.unresolved_merge_intent.is_none());

        let retry = land(&host).expect_err("a later attempt sees the settled Stop");
        assert!(
            matches!(retry, OrbitError::InvalidInput(ref m) if m == "landing attempt is already settled")
        );
        assert_eq!(
            *host.updates.lock().unwrap(),
            updates,
            "retry retains Stop evidence"
        );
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
    let (sandbox, forge, head, _) = forge_fixture(false, false);
    forge.job(&head, passed(1, 11));
    let policies = make_policies(&head);
    forge.with_state(|s| {
        s.observations = obs.into();
        s.policies = policies.into();
    });
    (sandbox, forge, head)
}

fn blocked_aggregate() -> Value {
    json!({"mergeStateStatus":"BLOCKED","statusCheckRollup":[{"__typename":"CheckRun","name":"CodeQL","status":"COMPLETED","conclusion":"NEUTRAL"}]})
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
    for case in CASES.split_whitespace() {
        eprintln!("pending evidence control: {case}");
        let (_sb, mut forge, head) = pending_forge(vec![blocked_aggregate()], |_| vec![]);
        let (mut patch, mut policy) = (
            blocked_aggregate(),
            pending_policy(&head, "IN_PROGRESS", true),
        );
        let (mut after, mut next_pol, mut exp_waits, mut merges, mut reason) =
            (None, None, 0, false, "cannot be merged");
        match case {
            "empty_contexts" => {
                patch["statusCheckRollup"] = json!([]);
                *policy_nodes(&mut policy) = json!([]);
            }
            "null_contexts" => policy_commit(&mut policy)["statusCheckRollup"] = Value::Null,
            "missing_contexts" => rm_key(policy_commit(&mut policy), "statusCheckRollup"),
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
                    (0..40).map(|_| if let Some(r) = req { json!({"name":big,"status":"COMPLETED","conclusion":c,"isRequired":r}) } else { json!({"name":big,"status":"COMPLETED","conclusion":c}) }).collect::<Vec<_>>()
                };
                patch["statusCheckRollup"] = json!(mk("NEUTRAL", None));
                policy["transcript"] = json!("untrusted-raw-payload-sentinel");
                *policy_nodes(&mut policy) = json!(mk("SUCCESS", Some(true)));
            }
            "optional" => {
                policy = pending_policy(&head, "IN_PROGRESS", false);
                patch["statusCheckRollup"] = json!([{"name":"optional","status":"QUEUED"}]);
                (exp_waits, reason) = (2, "within 10s");
            }
            "optional_failed_required_pending" => {
                patch["statusCheckRollup"] = json!([{"name":"clippy","workflowName":"CI","status":"IN_PROGRESS"},{"name":"coverage","status":"COMPLETED","conclusion":"FAILURE"}]);
                (exp_waits, reason) = (2, "within 10s");
            }
            "administrative" => policy = pending_policy(&head, "COMPLETED", true),
            "review" => patch["reviewDecision"] = json!("REVIEW_REQUIRED"),
            "missing_state" => (patch["state"], reason) = (Value::Null, "unavailable"),
            "review_failed" | "draft_failed" | "contradiction_failed" => {
                forge.context.owed_hosted_checks = vec!["CI / clippy".into()];
                patch["statusCheckRollup"] = json!([{"name":"clippy","workflowName":"CI","status":"COMPLETED","conclusion":"FAILURE"}]);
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
            // [ORB-30362] A null rollup is a head with no check reported yet:
            // the pending required check keeps the wait within its budget.
            "null_rollup" => {
                (patch["statusCheckRollup"], exp_waits, reason) = (Value::Null, 2, "within 10s")
            }
            "unreadable_rollup" => {
                (patch["statusCheckRollup"], reason) = (
                    json!({"unexpected": true}),
                    "status check rollup is unreadable",
                )
            }
            "auth" => (policy, reason) = (json!("auth"), "HTTP 401"),
            "foreign_policy" => {
                (policy, reason) = (pending_policy("foreign", "QUEUED", true), "current head")
            }
            "foreign_commit" => {
                (policy_commit(&mut policy)["oid"], reason) = (json!("foreign"), "current head")
            }
            "missing_policy" => (policy, reason) = (json!({}), "no pull request"),
            "required_neutral" | "required_skipped" => {
                policy = pending_policy(&head, "COMPLETED", true);
                let c = pick(case == "required_neutral", "NEUTRAL", "SKIPPED");
                policy_first(&mut policy)["conclusion"] = json!(c);
            }
            "missing_policy_head" => {
                rm_key(&mut policy["pull_request"], "headRefOid");
                reason = "current head";
            }
            "truncated" => {
                policy_contexts(&mut policy)["pageInfo"]["hasNextPage"] = json!(true);
                reason = "truncated";
            }
            "unknown_check" => {
                policy_first(&mut policy)["status"] = json!("UNRECOGNIZED");
                reason = "unreadable";
            }
            "contradiction" => {
                (patch["mergedAt"], reason) = (json!("2026-10-15T00:00:00Z"), "contradictory")
            }
            "head_changed" | "base_changed" => {
                let k = pick(case == "head_changed", "headRefOid", "baseRefName");
                (after, exp_waits, reason) =
                    (Some(json!({k: "foreign"})), 1, "delivery_evidence_stale");
            }
            "policy_changed" => {
                (next_pol, exp_waits) = (Some(pending_policy(&head, "QUEUED", false)), 1)
            }
            "timeout" | "changing_checks_timeout" => {
                (exp_waits, reason) = (2, "within 10s");
                if case == "changing_checks_timeout" {
                    let mut next = pending_policy(&head, "QUEUED", true);
                    policy_first(&mut next)["name"] = json!("another required job");
                    next_pol = Some(next);
                }
            }
            "cancelled" => {
                (after, exp_waits, reason) =
                    (Some(json!({"error":"execution cancelled"})), 1, "cancelled")
            }
            "owed" | "neutral" | "skipped" | "owed_absent" | "owed_foreign" => {
                forge.context.owed_hosted_checks = vec!["CI / clippy".into()];
                policy = pending_policy(&head, "IN_PROGRESS", false);
                if case == "owed_foreign" {
                    patch["statusCheckRollup"] =
                        json!([{"name":"clippy","workflowName":"Foreign","status":"QUEUED"}]);
                    (exp_waits, reason) = (2, "within 10s");
                } else if case != "owed_absent" {
                    let st = pick(case == "owed", "QUEUED", "COMPLETED");
                    let conc = pick(case == "neutral", "NEUTRAL", "SKIPPED");
                    patch["statusCheckRollup"] = json!([{"name":"clippy","workflowName":"CI","status":st,"conclusion":conc}]);
                }
                if case == "owed" {
                    (after, exp_waits, merges) =
                        (Some(json!({"mergeStateStatus":"CLEAN"})), 1, true);
                    // The head-bound read of the clean head sees the check finish too.
                    next_pol = Some(pending_policy(&head, "COMPLETED", false));
                }
            }
            _ => unreachable!(),
        }
        forge.with_state(|s| {
            s.observations = [Some(patch), after].into_iter().flatten().collect();
            s.policies = [Some(policy), next_pol].into_iter().flatten().collect();
        });
        let (result, waits) = land_poll(&forge, 10, 5);
        assert_eq!(waits.len(), exp_waits, "{case}: {result:?}");
        forge.assert_none(NO_RERUN_OR_UPDATE, case);
        forge.assert_sent("ci.commit_jobs", 0, case);
        forge.assert_sent("pr.merge", usize::from(merges), case);
        if merges {
            assert_landed(result, case);
            continue;
        }
        let err = result.unwrap_err().to_string();
        assert!(err.contains(reason), "{case}: {err}");
        if case == "cancelled" {
            continue;
        }
        let (raw, ev) = check_pending_refusal(&forge, case, &head, reason, &err);
        let (obs, req) = (&ev["observation"], &ev["observation"]["required_checks"]);
        match case {
            "empty_contexts" => {
                assert_eq!(obs["pr"]["rollup"]["original_count"], 0);
                assert_eq!(req["contexts"]["original_count"], 0);
                assert_eq!(req["outcome"], "parsed");
                let want = "blocked: required reviews or checks are not satisfied";
                assert_eq!(obs["classification"]["value"], want);
            }
            "null_contexts" | "missing_contexts" => {
                assert_eq!(req["outcome"], "parsed");
                assert_eq!(req["contexts"]["state"], "missing");
                let want = pick(case == "null_contexts", "null", "missing");
                assert_eq!(req["rollup_state"], want, "{case}");
            }
            "timeout" | "changing_checks_timeout" => {
                assert_eq!(req["outcome"], "parsed");
                assert_eq!(req["contexts"]["items"][0]["state"], "Pending");
                assert_eq!(obs["classification"]["value"], "pending");
            }
            "review" => {
                assert_eq!(obs["pr"]["review"]["value"], "REVIEW_REQUIRED");
                assert_eq!(req["state"], "not_collected");
            }
            "optional_failed_required_pending" => {
                assert_eq!(obs["pr"]["rollup"]["items"][1]["state"], "Failed");
                assert_eq!(req["outcome"], "parsed");
                assert_eq!(obs["classification"]["value"], "pending");
                assert_eq!(obs["checks"]["state"], "collected");
                assert_eq!(obs["checks"]["policy"], "branch_rules");
                assert_eq!(
                    obs["checks"]["required"]["items"][0]["name"]["value"],
                    "clippy"
                );
                assert_eq!(obs["checks"]["required"]["items"][0]["state"], "Pending");
                assert_eq!(
                    obs["checks"]["optional"]["items"][0]["name"]["value"],
                    "coverage"
                );
                assert_eq!(obs["checks"]["optional"]["items"][0]["state"], "Failed");
                assert_eq!(obs["checks"]["review_owed"]["original_count"], 0);
            }
            "auth" => assert_eq!(req["outcome"], "read_error"),
            "missing_policy" | "truncated" => assert_eq!(req["outcome"], "parse_error"),
            "foreign_policy" | "foreign_commit" | "missing_policy_head" => {
                assert_eq!(req["outcome"], "head_mismatch")
            }
            "unknown_check" => {
                assert_eq!(req["outcome"], "unreadable_state");
                assert_eq!(
                    req["contexts"]["items"][0]["provider_status"]["value"], "UNRECOGNIZED",
                    "{case}"
                );
            }
            "null_rollup" => {
                assert_eq!(obs["pr"]["rollup"]["state"], "null");
                assert_eq!(req["outcome"], "parsed");
                assert_eq!(req["contexts"]["items"][0]["state"], "Pending");
                assert_eq!(obs["classification"]["value"], "pending");
            }
            "unreadable_rollup" => {
                assert_eq!(obs["pr"]["rollup"]["state"], "unreadable");
                assert_eq!(req["state"], "not_collected");
            }
            "bounded_reason" => {
                let r = &ev["reason"];
                assert_eq!(r["truncated"], true);
                assert!(r["original_chars"].as_u64().unwrap() > 5000);
                let human = r["value"].as_str().unwrap();
                assert_eq!(human.chars().count(), 4096);
                assert!(human.ends_with("landing needs an unambiguous merged state"));
                assert!(!raw.contains(&secret), "{case}");
            }
            "bounded_redacted" => {
                assert!(
                    !raw.contains(&secret) && !raw.contains("untrusted-raw-payload-sentinel"),
                    "{case}"
                );
                for e in [&obs["pr"]["rollup"], &req["contexts"]] {
                    assert_eq!(
                        (&e["original_count"], &e["truncated"]),
                        (&json!(40), &json!(true))
                    );
                    assert_eq!(e["items"].as_array().unwrap().len(), 32);
                    let n = &e["items"][0]["name"];
                    assert_eq!(
                        (&n["original_chars"], &n["truncated"]),
                        (&json!(841), &json!(true))
                    );
                    assert_eq!(n["value"].as_str().unwrap().chars().count(), 512);
                }
                assert!(raw.len() < 160_000);
            }
            _ => {}
        }
        let reads = match case {
            c if ZERO_READS.split_whitespace().any(|z| z == c) => 0,
            "timeout" | "changing_checks_timeout" | "null_rollup" | "optional" | "owed_foreign" => {
                exp_waits
            }
            "head_changed" | "base_changed" | "optional_failed_required_pending" => 1,
            _ => exp_waits + 1,
        };
        forge.assert_sent("pr.required_checks", reads, case);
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
    const CASES: &str = "pass repeat repair_spent repeat_spent shared_budget transient_after_flake";
    for case in CASES.split_whitespace() {
        let spent = matches!(case, "repair_spent" | "repeat_spent");
        let (_sb, mut forge, head, base) = forge_fixture(true, spent);
        if case == "transient_after_flake" {
            forge.ci_retry_policy.max_attempts = 1;
        }
        let shared = case == "shared_budget";
        forge.job(
            &head,
            failed(1, 11, pick(shared, NETWORK_FLAKE, UNTOUCHED_TEST_FAILURE)),
        );
        forge.job(&base, passed(2, 21));
        let (bs, be) = pick(shared, ("14:06", "14:07"), ("14:02", "14:03"));
        let ts = [(11, "14:00", "14:01"), (21, bs, be), (12, "14:04", "14:05")];
        set_times(&forge, &ts);
        forge.set_after_rerun(match case {
            "pass" | "repair_spent" => passed(1, 12),
            "transient_after_flake" => failed(1, 12, NETWORK_FLAKE),
            _ => failed(1, 12, UNTOUCHED_TEST_FAILURE),
        });
        let outcome = land_now(&forge);
        forge.assert_sent("ci.rerun_failed", 1, case);
        forge.assert_none(&["pr.update_branch"], case);
        if matches!(case, "pass" | "repair_spent") {
            assert_landed(outcome, case);
            assert_eq!(forge.steps().last(), Some(&Complete));
            assert!(!forge.steps().iter().any(|s| matches!(s, Stop { .. })));
        } else {
            outcome.expect_err(case);
            let rep = matches!(case, "repeat" | "repeat_spent");
            forge.assert_step(pick(rep, StopForRequeue, STOP), case);
            let parts: &[&str] = match case {
                "transient_after_flake" => &[
                    "ci_infrastructure_retry_exhausted",
                    "classification=transient",
                    "attempts=1",
                ],
                "shared_budget" => &["CI retry was reserved", "observing without resending"],
                _ => &["classified `candidate`", "returns the task to the backlog"],
            };
            forge.assert_reason(case, parts);
        }
        let reruns = forge.history_notes("ci_check_rerun");
        assert_eq!(reruns.len(), 1, "{case}: record the rerun once");
        let r = &reruns[0];
        assert_eq!((&r["head"], &r["run_id"]), (&json!(head), &json!(1)));
        assert_eq!(
            (&r["jobs"][0]["job_id"], &r["jobs"][0]["check"]),
            (&json!(11), &json!("CI / clippy"))
        );
    }
}

/// Only a verified same-PR same-run later-attempt rerun releases a `ci_base_suspect` hold.
fn suspicion_only_history_cannot_admit_repair_from_a_non_pr_run() {
    let rows = [
        ("push_other_run", 3, 31, 1, "push"),
        ("dispatch_other_run", 3, 31, 1, "workflow_dispatch"),
        ("valid_pr_rerun", 1, 12, 2, "pull_request"),
    ];
    for (case, run_id, job_id, attempt, event) in rows {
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
        let after = pick(
            case == "stale_middle",
            failed(1, 12, UNTOUCHED_TEST_FAILURE),
            passed(1, 12),
        );
        forge.set_after_rerun(after);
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
    const CASES: &str = "fresh stale_job stale_run pull_request other_branch foreign_commit pending cancelled wrong_job";
    const GH: &str = "#!/bin/sh\nset -eu\ncase \"$*\" in\n *'/actions/runs/2/jobs'*) cat ci-jobs.json ;;\n *'/actions/runs') exit 1 ;;\n *'/actions/runs '*)\n  case \"$*\" in\n   *head_sha=*) printf '%s' '{\"total_count\":0,\"workflow_runs\":[]}' ;;\n   *event=push*branch=main*) cat ci-runs.json ;;\n   *) exit 1 ;;\n  esac ;;\n *) exit 1 ;;\nesac\n";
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
    let parents = git(
        &forge.repo,
        &["rev-parse", &format!("{head}^1"), &format!("{head}^2")],
    );
    assert_eq!(
        parents,
        format!("{cand}\n{fixed}"),
        "merged head has candidate + fixed base"
    );
    assert_eq!(
        forge.sent("pr.merge")[0]["reviewed_head_sha"],
        head.as_str()
    );
    let steps = forge.steps();
    assert_eq!(steps.last(), Some(&Complete), "{steps:?}");
    assert!(!steps.iter().any(|s| matches!(s, Stop { .. })), "{steps:?}");
    let updates = forge.updates.lock().unwrap().clone();
    let kept = updates
        .iter()
        .filter_map(|u| u.observed.as_ref())
        .all(|o| o.candidate.commit == cand);
    assert!(
        kept,
        "the owner observes the validated candidate, never the merged head"
    );
    let ev = evidence_of(&forge);
    assert_eq!(ev["updated_head"], head.as_str(), "{ev}");
    let rec = ev["check_recovery"][0].as_str().unwrap();
    assert_contains(rec, &["inherited", &fixed], "check_recovery");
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
        let tip = pick(tip_ok, passed(3, 31), failed(3, 31, CLIPPY_DEAD_CODE));
        inherited_jobs(&forge, &cand, &base, &fixed, tip);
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
        let step = pick(spent && tip_ok, StopForRequeue, Stop { repairable: rep });
        forge.assert_step(step, label);
        let r = forge.stop_reason();
        let ex = "Process completed with exit code 101";
        assert_contains(&r, &["CI / clippy", sig, ex], label);
        if rep {
            assert!(
                r.contains("automatic repair") && !r.contains("stays in review"),
                "{label}: {r}"
            );
        } else if spent {
            let p = [
                "automatic repair is already spent",
                "returns the task to the backlog",
            ];
            assert_contains(&r, &p, label);
        } else {
            let ok = r.contains("base never recovered") && r.contains("stays in review");
            assert!(ok && !r.contains("automatic repair"), "{label}: {r}");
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
        let sig = "cannot find value `delivered` in this scope";
        let ex = "Process completed with exit code 101";
        forge.assert_reason("candidate-caused", &["classified `candidate`", sig, ex]);
        assert!(err.to_string().contains("classified `candidate`"), "{err}");
        forge.assert_none(NO_MERGE_OR_UPDATE, "candidate failure");
        forge.assert_sent("ci.rerun_failed", 1, "candidate failure");
        let ledger = ci_failure_ledger(&forge.history.lock().unwrap());
        let [e] = ledger.as_slice() else {
            panic!("one recorded failure, got {ledger:?}");
        };
        assert_eq!(e.record.class, CiFailureClass::Unknown);
        assert_eq!(e.class, CiFailureClass::Code);
        assert_eq!(e.record.head_sha, cand);
        assert_eq!(e.changes.len(), 1, "candidate failure: {e:?}");
    }
}

fn untouched_failure_requires_the_same_signature_unchanged_head_rerun() {
    const UNTOUCHED: &str = "error[vulnerability]: allocator shim corrupts memory\n    ┌─ /home/runner/work/repo/repo/README.md:365:1\n";
    const CHANGED: &str = "error[vulnerability]: allocator shim corrupts memory\n    ┌─ /home/runner/work/repo/repo/work.txt:365:1\n";
    const UNCHANGED_GH: &str = "error[workflow]: invalid action pin\n    ┌─ /home/runner/work/repo/repo/.github/workflows/ci.yml:12:1\n";
    const CASES: &str =
        "stale changed fresh_green fresh_red github_stale github_changed stale_pass";
    for case in CASES.split_whitespace() {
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
        let bjob = pick(
            case == "fresh_red",
            failed(2, 21, CLIPPY_DEAD_CODE),
            passed(2, 21),
        );
        forge.job(&base, bjob);
        if reruns {
            let rlog = pick(case == "github_stale", UNCHANGED_GH, UNTOUCHED);
            forge.set_after_rerun(failed(1, 12, rlog));
        } else if case == "stale_pass" {
            forge.set_after_rerun(passed(1, 12));
        }
        set_times(&forge, &[(11, "14:00", "14:01"), (21, "12:00", "12:01")]);
        let (cap, ref_base) = (forge.clone(), base.clone());
        let input = json!({"max_wait_seconds": 60, "poll_interval_seconds": 30});
        let outcome = with_vcs_retry_wait(
            move |_| {
                if case.starts_with("fresh_") {
                    cap.with_state(|s| {
                        let fg = case == "fresh_green";
                        let j = pick(fg, passed(3, 31), failed(3, 31, UNTOUCHED));
                        s.jobs.insert(ref_base.clone(), j);
                        s.job_times.insert(31, (at("14:02"), at("14:03")));
                    });
                }
            },
            || land_with(forge.as_ref(), input),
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
            let cj = forge.sent("ci.commit_jobs");
            assert!(
                cj.iter().filter(|i| i["commit"] == base).count() >= 2,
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
    let is_unavail = matches!(
        err,
        OrbitError::DeliveryRefused {
            refusal: DeliveryRefusal::ForgeObservationUnavailable,
            ..
        }
    );
    assert!(is_unavail, "unreadable log: {err}");
    let p1 = [
        "the failure was not classified",
        "the log of 'CI / clippy' could not be read",
    ];
    assert_contains(&err.to_string(), &p1, "unreadable log");
    forge.assert_step(STOP, "unreadable log");
    forge.assert_none(NO_RERUN_UPDATE_OR_MERGE, "unreadable log");

    let (_sb, mut forge, cand, _) = forge_fixture(false, false);
    forge.context.owed_hosted_checks = vec!["Extra / optional".into()];
    forge.job(&cand, failed(1, 11, NETWORK_FLAKE));
    forge.with_state(|s| s.extra_unanswered_check = true);
    let err = land_now(&forge).expect_err("a spent transient rerun stays in review");
    let is_inc = matches!(
        err,
        OrbitError::DeliveryRefused {
            refusal: DeliveryRefusal::CheckEvidenceInconclusive,
            ..
        }
    );
    assert!(is_inc, "spent transient: {err}");
    let p2 = [
        "classified `transient`",
        "it failed again after its one rerun, so the candidate stays in review",
    ];
    assert_contains(&err.to_string(), &p2, "spent transient");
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
        a_mismatched_merged_pr_resolves_the_intent_before_stopping_later_attempts,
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
    let (_sb, forge, head, base) = forge_fixture(false, false);
    forge.job(&head, passed(1, 11));
    let expired = PrBaseUpdateReservation {
        execution: "handoff-0".into(),
        repository: forge.context.candidate.repository.clone(),
        pr_number: "42".into(),
        head_sha: head,
        head_branch: forge.context.candidate.source_branch.clone(),
        base_branch: forge.context.candidate.base_branch.clone(),
        base_sha: base,
        deadline_ms: 1,
        evidence: json!({"cause": "absent_emission"}),
    };
    forge.history.lock().unwrap().push(history_row(
        "system",
        PR_BASE_UPDATE_RESERVED_EVENT,
        Some(serde_json::to_string(&expired).unwrap()),
    ));
    let error = land_now(&forge).expect_err("refresh_base expired reservation holds");
    assert!(
        matches!(
            error,
            OrbitError::DeliveryRefused {
                refusal: DeliveryRefusal::CompletionBudgetExpired,
                ..
            }
        ),
        "refresh_base: expected CompletionBudgetExpired hold, got {error:?}"
    );
    let refusal: OwnerLandingRefusal = serde_json::from_str(&forge.last_evidence()).unwrap();
    assert_eq!(refusal.waiting_gate, None);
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
    let error = land_now(&forge).expect_err("wait_for_current_gates expiry holds");
    assert!(
        matches!(
            error,
            OrbitError::DeliveryRefused {
                refusal: DeliveryRefusal::ForgeObservationUnavailable,
                ..
            }
        ),
        "wait_for_current_gates: expected ForgeObservationUnavailable hold, got {error:?}"
    );
    let refusal: OwnerLandingRefusal = serde_json::from_str(&forge.last_evidence()).unwrap();
    assert_eq!(
        refusal.waiting_gate,
        Some(LandingWaitGate::ForgeObservationUnavailable)
    );
    assert_eq!(refusal.observation["completion_budget_expired"], true);
    forge.assert_none(&["pr.merge"], "wait_for_current_gates expiry");
}

/// A reservation that is still running does not turn a spent attempt into an
/// expired reservation: the stop stays behind the forge gate and is retried.
fn a_spent_attempt_with_a_live_reservation_stays_retryable() {
    let (_sb, forge, head, base) = forge_fixture(false, false);
    forge.job(&head, passed(1, 11));
    push_reservation(&forge, "absent_emission", head, base, 10_000_000);
    let clock = Arc::new(AtomicU64::new(1_000_000));
    // Past the attempt's budget, well inside the reservation's.
    forge.with_state(|s| s.history_clock = Some((clock.clone(), 2_000_000)));
    let error = with_prerequisite_clock(
        move || clock.load(Ordering::SeqCst),
        |_, _| {},
        || land_with(&forge, json!({"max_wait_seconds": 30})),
    )
    .expect_err("a spent attempt holds");
    assert!(
        matches!(
            error,
            OrbitError::DeliveryRefused {
                refusal: DeliveryRefusal::ForgeObservationUnavailable,
                ..
            }
        ),
        "{error:?}"
    );
    let refusal: OwnerLandingRefusal = serde_json::from_str(&forge.last_evidence()).unwrap();
    assert_eq!(
        refusal.waiting_gate,
        Some(LandingWaitGate::ForgeObservationUnavailable)
    );
    forge.assert_none(&["pr.merge"], "spent attempt");
}

/// A reservation that manages its own retries is not a missing one: only a
/// pull request with no reservation is diagnosed for an absent check.
fn a_reservation_that_retries_on_its_own_is_never_diagnosed_as_an_absent_check() {
    for cause in ["base_inherited_refresh", "inherited", "auto_fix_landed"] {
        let (_sb, forge, head, base) = forge_fixture(false, false);
        forge.job(&head, passed(1, 11));
        // Blocked on a required check this head has never reported.
        let unreported = json!([{"context": "unreported", "app_id": null}]);
        forge.with_state(|s| {
            s.merge_states = ["BLOCKED"].into();
            s.review_decision = Some("APPROVED");
            s.gates = vec![json!({
                "gates_passed": false,
                "required": unreported,
                "missing": unreported,
            })]
            .into();
        });
        push_reservation(&forge, cause, head, base, 1);
        let clock = Arc::new(AtomicU64::new(1_000_000));
        let (now, waited) = (clock.clone(), clock);
        let result = with_prerequisite_clock(
            move || now.load(Ordering::SeqCst),
            |_, _| {},
            || {
                with_vcs_retry_wait(
                    move |wait| {
                        waited.fetch_add(wait.as_millis() as u64, Ordering::SeqCst);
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
        result.expect_err("a blocked pull request holds");
        // The hold comes from watching the pull request's required checks,
        // not from a failure before the gates were read.
        let refusal: OwnerLandingRefusal = serde_json::from_str(&forge.last_evidence()).unwrap();
        assert_eq!(
            refusal.waiting_gate,
            Some(LandingWaitGate::RequiredChecksPending),
            "{cause}"
        );
        forge.assert_none(&["ci.emission_evidence", "pr.merge"], cause);
    }
}

fn push_reservation(forge: &FakeForge, cause: &str, head: String, base: String, deadline_ms: u64) {
    let candidate = &forge.context.candidate;
    let reservation = PrBaseUpdateReservation {
        execution: "handoff-0".into(),
        repository: candidate.repository.clone(),
        pr_number: "42".into(),
        head_sha: head,
        head_branch: candidate.source_branch.clone(),
        base_branch: candidate.base_branch.clone(),
        base_sha: base,
        deadline_ms,
        evidence: json!({ "cause": cause }),
    };
    forge.history.lock().unwrap().push(history_row(
        "system",
        PR_BASE_UPDATE_RESERVED_EVENT,
        Some(serde_json::to_string(&reservation).unwrap()),
    ));
}

/// The owner's merge rereads the base the verdict judged. A retarget or a
/// tip advance while merge capabilities resolve refuses as stale evidence,
/// with no merge intent and no merge request.
fn a_base_that_moves_before_the_owner_merge_refuses_it() {
    for moved in ["retarget", "advance"] {
        let (_sb, forge, head, _) = forge_fixture(false, false);
        forge.job(&head, passed(1, 11));
        forge.with_state(|s| s.base_move = Some(moved));
        let error = land_now(&forge).expect_err(moved);
        let message = error.to_string();
        assert!(
            matches!(
                error,
                OrbitError::DeliveryRefused {
                    refusal: DeliveryRefusal::EvidenceStale,
                    ..
                }
            ),
            "{moved}: {message}"
        );
        let why = if moved == "retarget" {
            "now targets base 'other-base'"
        } else {
            "moved from base-tip to moved-tip"
        };
        assert_contains(&message, &[why, "no merge was sent"], moved);
        forge.assert_none(&["pr.merge"], moved);
        assert!(
            !forge
                .steps()
                .iter()
                .any(|step| matches!(step, PublishIntent { .. })),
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
        let (_sb, forge, head, _) = forge_fixture(false, false);
        forge.job(&head, passed(1, 11));
        forge.with_state(|s| {
            if case == "base reread" {
                s.budget_expired_graphql_read = Some(2);
            } else {
                s.budget_expired_policy_read = Some(2);
            }
        });
        let (result, waits) = land_poll(&forge, 30, 5);
        let error = result.expect_err(case);
        assert!(
            matches!(
                error,
                OrbitError::DeliveryRefused {
                    refusal: DeliveryRefusal::CompletionBudgetExpired,
                    ..
                }
            ),
            "{case}: expected CompletionBudgetExpired hold, got {error:?}"
        );
        assert_contains(
            &error.to_string(),
            &[
                "delivery_completion_budget_expired",
                needle,
                "no merge was sent",
            ],
            case,
        );
        assert!(
            !error.to_string().contains("delivery_evidence_stale"),
            "{case}: {error}"
        );
        assert!(waits.is_empty(), "{case}: expiry refuses without repolling");
        forge.assert_sent("pr.merge", 0, case);
        assert!(
            !forge
                .steps()
                .iter()
                .any(|step| matches!(step, PublishIntent { .. })),
            "{case}: no merge intent"
        );
        forge.assert_step(STOP, case);
    }
}

fn unsent_merge_holds_and_next_attempt_lands() {
    let (_sb, forge, head, _) = forge_fixture(false, false);
    forge.job(&head, passed(1, 11));
    forge.with_state(|s| s.merge_not_sent = true);
    *forge.fail_stop.lock().unwrap() = true;
    let error = land_now(&forge).expect_err("unrecorded stop holds");
    let message = error.to_string();
    assert!(
        matches!(
            error,
            OrbitError::DeliveryRefused {
                refusal: DeliveryRefusal::ForgeObservationUnavailable,
                ..
            }
        ),
        "{message}"
    );
    assert!(message.contains("candidate stays in review"), "{message}");
    assert!(
        message.contains("no stop or waiting gate was recorded"),
        "{message}"
    );
    assert!(
        message.contains("owner's landing outbox reopens"),
        "{message}"
    );
    assert!(message.contains("`orbit task retry-handoff`"), "{message}");
    let steps = forge.steps();
    assert!(matches!(
        steps.as_slice(),
        [PublishIntent { .. }, ResolveIntent { merged: false, .. }]
    ));
    let before = forge.ops.lock().unwrap().len();
    assert_landed(land_now(&forge), "retry after unrecorded stop");
    let ops = forge.ops.lock().unwrap();
    let retry = &ops[before..];
    let status = retry.iter().position(|(op, _)| op == "pr.status").unwrap();
    let merge = retry.iter().position(|(op, _)| op == "pr.merge").unwrap();
    assert!(
        status < merge,
        "retry rechecks candidate before merging: {retry:?}"
    );
    drop(ops);
    forge.assert_sent("pr.merge", 2, "one unsent merge and one retry");

    let (_sb, forge, head, _) = forge_fixture(false, false);
    forge.job(&head, passed(1, 11));
    forge.with_state(|s| s.merge_not_sent = true);
    let error = land_now(&forge).expect_err("unsent merge holds");
    assert!(
        matches!(
            error,
            OrbitError::DeliveryRefused {
                refusal: DeliveryRefusal::ForgeObservationUnavailable,
                ..
            }
        ),
        "{error}"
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

    let (_sb, mut forge, head, _) = forge_fixture(false, false);
    forge.job(&head, passed(1, 11));
    forge.with_state(|s| s.merge_errors = vec![(true, "timeout after send".into())].into());
    assert!(
        land_now(&forge)
            .expect_err("uncertain merge fails")
            .to_string()
            .contains("timeout after send")
    );
    let updates = forge.updates.lock().unwrap().clone();
    let intent = updates
        .iter()
        .find_map(|u| match &u.step {
            PublishIntent { intent_id } => Some(intent_id.clone()),
            _ => None,
        })
        .unwrap();
    assert!(
        !updates
            .iter()
            .any(|u| matches!(u.step, ResolveIntent { .. }))
    );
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
    with_vcs_retry_wait(
        |_| {},
        || {
            let run = |case: &str, states: &[&'static str], review: &'static str| {
                let (_sb, forge, head, _) = forge_fixture(false, false);
                forge.job(&head, passed(1, 11));
                forge.with_state(|s| {
                    s.merge_states = states.iter().copied().collect();
                    s.review_decision = Some(review);
                });
                let max = pick(case == "settles", 15, 0);
                let res = land_with(
                    &forge,
                    json!({"max_wait_seconds": max, "poll_interval_seconds": 5}),
                );
                if case == "settles" {
                    assert_landed(res, case);
                    forge.assert_sent("pr.merge", 1, case);
                    forge.assert_sent("pr.status", 4, case);
                } else {
                    assert!(res.is_err(), "{case}");
                    forge.assert_sent("pr.status", 1, case);
                    forge.assert_none(&["pr.merge"], case);
                    forge.assert_step(STOP, case);
                    let evidence = forge.last_evidence();
                    let orbit_types::workflow::handoff::LandingStopEvidence::OwnerRefusal(ev) =
                        orbit_types::workflow::handoff::LandingStopEvidence::parse(&evidence)
                    else {
                        panic!("{case}: stop evidence is the owner landing refusal: {evidence}");
                    };
                    let (reason, merge_state, class) = match case {
                        "expires" => ("did not reach a merged state", "UNKNOWN", "pending"),
                        "review" => (
                            "review is required (REVIEW_REQUIRED)",
                            "BLOCKED",
                            "required_check_refusal",
                        ),
                        _ => ("did not reach a merged state", "BLOCKED", "pending"),
                    };
                    assert!(
                        ev.reason.value.contains(reason),
                        "{case}: {}",
                        ev.reason.value
                    );
                    let seen: Value = serde_json::from_str(&evidence).unwrap();
                    assert_eq!(
                        seen["observation"]["pr"]["merge_state"]["value"], merge_state,
                        "{case}: {evidence}"
                    );
                    assert_eq!(
                        seen["observation"]["classification"]["value"], class,
                        "{case}: {evidence}"
                    );
                }
            };
            run("settles", &["UNKNOWN", "PENDING", "CLEAN"], "");
            run("expires", &["UNKNOWN"], "");
            run("review", &["BLOCKED"], "REVIEW_REQUIRED");
            run("administrative", &["BLOCKED"], "");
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
    let report = json!({"run_id": "run-1", "criteria": [
        {"criterion": 1, "status": "partial", "reason": "deferred",
         "owed_to": "bubblewrap_tests", "bubblewrap_tests": ["orbit-engine example::test"]},
        {"criterion": 2, "status": "unmet", "reason": "operator accepted"}
    ]});
    for (approved, blocked) in [(true, false), (false, false), (true, true)] {
        let (_sb, mut forge, head, _) = forge_fixture(false, false);
        forge.context.operator_approved = approved;
        forge.job(&head, passed(1, 11));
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
        let (_sb, forge, head, _) = forge_fixture(false, false);
        forge.job(&head, passed(1, 11));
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
        let updates = forge.updates.lock().unwrap().clone();
        let complete = updates.iter().find(|u| u.step == Complete).unwrap();
        let seen =
            orbit_types::workflow::ObservedEvidence::from_completion_evidence(&complete.evidence);
        let settlement = orbit_types::workflow::UnmetCriteriaReport::settle(
            &forge.history.lock().unwrap(),
            &seen,
        );
        assert!(settlement.hold.is_none(), "{case}: {settlement:?}");
        let met = settlement.met.expect("criterion met by pipeline");
        assert_eq!(met.criteria.len(), 1, "{case}: {met:?}");
        assert_eq!(met.criteria[0].criterion, 1, "{case}");
        assert_eq!(
            met.criteria[0].owed_to,
            orbit_types::workflow::PostHandoffEvidence::BubblewrapTests,
            "{case}"
        );
        assert_eq!(
            forge.state.lock().unwrap().bubblewrap_calls,
            vec![(42, head)],
            "{case}: verified preflight head once without failing on second read"
        );
    }
}

fn uncertain_merge_recovery_uses_preflight_bubblewrap_only_for_verified_head() {
    let test_id = "orbit-engine example::test";

    // Matching verified head: Attempt 1 fails uncertainly after PublishIntent and
    // remote merge; Attempt 2 reconciles with a failing second artifact read and
    // settles the Bubblewrap partial once.
    {
        let (_sb, mut forge, head, _) = forge_fixture(false, false);
        forge.job(&head, passed(1, 11));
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

        let first_err = land_now(&forge).expect_err("first attempt stops on uncertain merge");
        assert!(
            first_err
                .to_string()
                .contains("connection reset after merge"),
            "{first_err}"
        );
        let intent_id = forge
            .updates
            .lock()
            .unwrap()
            .iter()
            .find_map(|u| match &u.step {
                PublishIntent { intent_id } => Some(intent_id.clone()),
                _ => None,
            })
            .expect("publish intent recorded before merge");
        forge.updates.lock().unwrap().clear();
        forge.context.unresolved_merge_intent = Some(intent_id.clone());

        assert_landed(
            land_now(&forge),
            "uncertain merge recovery at verified head",
        );
        forge.assert_sent("pr.merge", 1, "reconciliation never sends another merge");
        let updates = forge.updates.lock().unwrap().clone();
        assert!(
            matches!(updates[0].step, ResolveIntent { merged: true, .. }),
            "reconciled intent resolved merged first"
        );
        let complete = updates.iter().find(|u| u.step == Complete).unwrap();
        let seen =
            orbit_types::workflow::ObservedEvidence::from_completion_evidence(&complete.evidence);
        let settlement = orbit_types::workflow::UnmetCriteriaReport::settle(
            &forge.history.lock().unwrap(),
            &seen,
        );
        assert!(settlement.hold.is_none(), "{settlement:?}");
        let met = settlement.met.expect("criterion met once");
        assert_eq!(met.criteria.len(), 1, "{met:?}");
        assert_eq!(met.criteria[0].criterion, 1);
        assert_eq!(
            met.criteria[0].owed_to,
            orbit_types::workflow::PostHandoffEvidence::BubblewrapTests
        );
        assert_eq!(
            forge.state.lock().unwrap().bubblewrap_calls,
            vec![(42, head)],
            "recovery consumes persisted preflight for matching head"
        );
    }

    // Head mismatch: Attempt 1 verified `cand` in PublishIntent, then a clean
    // base update moved the PR to `new_head` and merged `new_head` while
    // hosted_bubblewrap_tests fails. Preflight for `cand` must not settle `new_head`.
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
        let updates = forge.updates.lock().unwrap().clone();
        let complete = updates.iter().find(|u| u.step == Complete).unwrap();
        let seen =
            orbit_types::workflow::ObservedEvidence::from_completion_evidence(&complete.evidence);
        assert!(
            !seen.iter().any(|ev| {
                ev.kind == orbit_types::workflow::PostHandoffEvidence::BubblewrapTests
            }),
            "preflight for old head must not apply to new_head: {seen:?}"
        );
        let settlement = orbit_types::workflow::UnmetCriteriaReport::settle(
            &forge.history.lock().unwrap(),
            &seen,
        );
        assert!(
            settlement.hold.is_some(),
            "missing coverage for new_head keeps criterion held: {settlement:?}"
        );
        assert!(settlement.met.is_none(), "{settlement:?}");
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

/// Recovering a merge intent whose pull request merged carries the post-handoff
/// evidence the ordinary route does, so a partial owed to the merge or to the
/// required checks is met only by what the recovery observed.
fn recovered_merge_intent_carries_post_handoff_evidence() {
    // (label, required-checks answer, whether the checks partial is met)
    type ChecksAnswer = fn(&str) -> Value;
    let rows: [(&str, ChecksAnswer, bool); 27] = [
        (
            "successful rerun after failure",
            |head| completed_check_policy(head, "SUCCESS", Some(&["clippy"])),
            true,
        ),
        (
            "pending",
            |head| pending_policy(head, "IN_PROGRESS", true),
            false,
        ),
        (
            "other head",
            |_| {
                pending_policy(
                    "0000000000000000000000000000000000000000",
                    "COMPLETED",
                    true,
                )
            },
            false,
        ),
        ("unreadable", |_| json!("auth"), false),
        (
            "unrelated workflow",
            |head| {
                let mut p = completed_check_policy(head, "SKIPPED", Some(&["clippy"]));
                let suite = &mut p["pull_request"]["commits"]["nodes"][0]["commit"]["checkSuites"]
                    ["nodes"][0];
                suite["workflowRun"]["workflow"]["databaseId"] = json!(11);
                p
            },
            true,
        ),
        (
            "unrelated app",
            |head| {
                let mut p = completed_check_policy(head, "NEUTRAL", Some(&["clippy"]));
                p["pull_request"]["commits"]["nodes"][0]["commit"]["checkSuites"]["nodes"][0]["app"]
                    ["databaseId"] = json!(2);
                p
            },
            true,
        ),
        (
            "unresolved failed identity",
            |head| {
                let mut p = completed_check_policy(head, "SKIPPED", Some(&["clippy"]));
                let suite = &mut p["pull_request"]["commits"]["nodes"][0]["commit"]["checkSuites"]
                    ["nodes"][0];
                suite["app"] = Value::Null;
                p
            },
            false,
        ),
        (
            "unresolved required identity",
            |head| {
                let mut p = completed_check_policy(head, "NEUTRAL", Some(&[]));
                p["pull_request"]["commits"]["nodes"][0]["commit"]["statusCheckRollup"]["contexts"]
                    ["nodes"][0]["checkSuite"]["app"] = Value::Null;
                p
            },
            false,
        ),
        (
            "truncated history",
            |head| {
                let mut p = completed_check_policy(head, "SKIPPED", Some(&[]));
                let suites = &mut p["pull_request"]["commits"]["nodes"][0]["commit"]["checkSuites"];
                suites["pageInfo"]["hasNextPage"] = json!(true);
                p
            },
            false,
        ),
        (
            "success with unresolved identity",
            |head| {
                let mut p = completed_check_policy(head, "SUCCESS", None);
                p["pull_request"]["commits"]["nodes"][0]["commit"]["statusCheckRollup"]["contexts"]
                    ["nodes"][0]["checkSuite"] = Value::Null;
                p
            },
            true,
        ),
        (
            "skipped after failure",
            |head| completed_check_policy(head, "SKIPPED", Some(&["clippy"])),
            false,
        ),
        (
            "neutral after failure",
            |head| completed_check_policy(head, "NEUTRAL", Some(&["clippy"])),
            false,
        ),
        (
            "skipped with inconclusive history",
            |head| completed_check_policy(head, "SKIPPED", None),
            false,
        ),
        (
            "neutral with inconclusive history",
            |head| completed_check_policy(head, "NEUTRAL", None),
            false,
        ),
        (
            "skipped with complete never-failed history",
            |head| completed_check_policy(head, "SKIPPED", Some(&[])),
            true,
        ),
        (
            "classic policy missing configured check from head rollup",
            |head| {
                multi_check_policy(
                    head,
                    vec![check_node("Build", Some(1), true, "SUCCESS")],
                    Some(vec![
                        json!({"context": "Build", "app": {"databaseId": 1}}),
                        json!({"context": "Test", "app": {"databaseId": 1}}),
                    ]),
                    Some(json!([])),
                )
            },
            false,
        ),
        (
            "ruleset policy missing configured check from head rollup",
            |head| {
                multi_check_policy(
                    head,
                    vec![check_node("Build", Some(1), true, "SUCCESS")],
                    None,
                    Some(json!([{
                        "type": "required_status_checks",
                        "parameters": {
                            "required_status_checks": [
                                {"context": "Build", "integration_id": 1},
                                {"context": "Test", "integration_id": 1}
                            ]
                        }
                    }])),
                )
            },
            false,
        ),
        (
            "configured check answered only by wrong app",
            |head| {
                multi_check_policy(
                    head,
                    vec![
                        check_node("Build", Some(1), true, "SUCCESS"),
                        check_node("Test", Some(2), false, "SUCCESS"),
                    ],
                    Some(vec![
                        json!({"context": "Build", "app": {"databaseId": 1}}),
                        json!({"context": "Test", "app": {"databaseId": 1}}),
                    ]),
                    Some(json!([])),
                )
            },
            false,
        ),
        (
            "classic and ruleset configured checks both covered",
            |head| {
                multi_check_policy(
                    head,
                    vec![
                        check_node("Build", Some(1), true, "SUCCESS"),
                        check_node("Test", Some(1), true, "SUCCESS"),
                    ],
                    Some(vec![json!({"context": "Build", "app": {"databaseId": 1}})]),
                    Some(json!([{
                        "type": "required_status_checks",
                        "parameters": {
                            "required_status_checks": [
                                {"context": "Test", "integration_id": 1}
                            ]
                        }
                    }])),
                )
            },
            true,
        ),
        (
            "unknown classic policy (baseRef null)",
            |head| {
                let mut p = completed_check_policy(head, "SUCCESS", Some(&[]));
                p["pull_request"]["baseRef"] = Value::Null;
                p
            },
            false,
        ),
        (
            "unknown ruleset policy (effective_rules omitted)",
            |head| {
                multi_check_policy(
                    head,
                    vec![check_node("Build", Some(1), true, "SUCCESS")],
                    Some(vec![json!({"context": "Build", "app": {"databaseId": 1}})]),
                    None,
                )
            },
            false,
        ),
        (
            "truncated ruleset policy",
            |head| {
                let rules: Vec<_> = (0..100)
                    .map(|_| json!({"type": "non_fast_forward"}))
                    .collect();
                multi_check_policy(
                    head,
                    vec![check_node("Build", Some(1), true, "SUCCESS")],
                    Some(vec![json!({"context": "Build", "app": {"databaseId": 1}})]),
                    Some(Value::Array(rules)),
                )
            },
            false,
        ),
        (
            "REST classic protection requires an unreported check",
            |head| {
                let mut policy = multi_check_policy(
                    head,
                    vec![check_node("Build", Some(1), true, "SUCCESS")],
                    None,
                    Some(json!([{
                        "type": "required_status_checks",
                        "parameters": {
                            "required_status_checks": [
                                {"context": "Build", "integration_id": 1}
                            ]
                        }
                    }])),
                );
                policy["classic_protection"] = json!({
                    "required_status_checks": {"checks": [{"context": "Test", "app_id": 1}]}
                });
                policy
            },
            false,
        ),
        (
            // Formation's shape: admins are not enforced, so GitHub flags the
            // classic check optional to the admin token that reads it.
            "REST classic check passes unflagged",
            |head| {
                let mut policy = multi_check_policy(
                    head,
                    vec![
                        check_node("Build", Some(1), true, "SUCCESS"),
                        check_node("Test", Some(1), false, "SUCCESS"),
                    ],
                    None,
                    Some(json!([{
                        "type": "required_status_checks",
                        "parameters": {
                            "required_status_checks": [
                                {"context": "Build", "integration_id": 1}
                            ]
                        }
                    }])),
                );
                policy["classic_protection"] = json!({
                    "required_status_checks": {"checks": [{"context": "Test", "app_id": 1}]}
                });
                policy
            },
            true,
        ),
        (
            // Formation's shape: admins are not enforced, so GitHub flags the
            // classic check optional to the admin token that reads it.
            "REST classic check fails unflagged",
            |head| {
                let mut policy = multi_check_policy(
                    head,
                    vec![
                        check_node("Build", Some(1), true, "SUCCESS"),
                        check_node("Test", Some(1), false, "FAILURE"),
                    ],
                    None,
                    Some(json!([{
                        "type": "required_status_checks",
                        "parameters": {
                            "required_status_checks": [
                                {"context": "Build", "integration_id": 1}
                            ]
                        }
                    }])),
                );
                policy["classic_protection"] = json!({
                    "required_status_checks": {"checks": [{"context": "Test", "app_id": 1}]}
                });
                policy
            },
            false,
        ),
        (
            // Formation's shape: admins are not enforced, so GitHub flags the
            // classic check optional to the admin token that reads it.
            "REST classic check passes from another app",
            |head| {
                let mut policy = multi_check_policy(
                    head,
                    vec![
                        check_node("Build", Some(1), true, "SUCCESS"),
                        check_node("Test", Some(2), false, "SUCCESS"),
                    ],
                    None,
                    Some(json!([{
                        "type": "required_status_checks",
                        "parameters": {
                            "required_status_checks": [
                                {"context": "Build", "integration_id": 1}
                            ]
                        }
                    }])),
                );
                policy["classic_protection"] = json!({
                    "required_status_checks": {"checks": [{"context": "Test", "app_id": 1}]}
                });
                policy
            },
            false,
        ),
        (
            "empty branch policy",
            |head| {
                multi_check_policy(
                    head,
                    vec![check_node("Build", Some(1), true, "SUCCESS")],
                    None,
                    Some(json!([])),
                )
            },
            false,
        ),
    ];
    for (label, policy, checks_met) in rows {
        let (_sb, mut forge, head, _) = forge_fixture(false, false);
        forge.context.unresolved_merge_intent = Some("handoff-1:42".into());
        forge.push_history(owed_report(&["merged", "required_checks"]));
        let policy = policy(&head);
        forge.with_state(|s| {
            s.merged = true;
            s.policies = vec![policy].into();
        });
        assert_landed(land_now(&forge), label);
        forge.assert_none(&["pr.merge"], label);
        let updates = forge.updates.lock().unwrap().clone();
        assert!(
            matches!(updates[0].step, ResolveIntent { merged: true, .. }),
            "{label}: the recovered intent resolves merged first"
        );
        let complete = updates.iter().find(|u| u.step == Complete).unwrap();
        let evidence: Value = serde_json::from_str(&complete.evidence).unwrap();
        let kinds: Vec<&str> = evidence["post_handoff_evidence"]
            .as_array()
            .unwrap_or_else(|| panic!("{label}: no post-handoff evidence: {evidence}"))
            .iter()
            .map(|seen| seen["kind"].as_str().unwrap())
            .collect();
        assert_eq!(
            kinds,
            if checks_met {
                vec!["merged", "required_checks"]
            } else {
                vec!["merged"]
            },
            "{label}"
        );
        forge.assert_sent("pr.required_checks", 1, label);
    }

    // Nothing owed to the checks: they are not read at all.
    let (_sb, mut forge, _, _) = forge_fixture(false, false);
    forge.context.unresolved_merge_intent = Some("handoff-1:42".into());
    forge.push_history(owed_report(&["merged"]));
    forge.with_state(|s| s.merged = true);
    assert_landed(land_now(&forge), "merge-only partial");
    forge.assert_none(&["pr.merge", "pr.required_checks"], "merge-only partial");
    let updates = forge.updates.lock().unwrap().clone();
    let complete = updates.iter().find(|u| u.step == Complete).unwrap();
    let evidence: Value = serde_json::from_str(&complete.evidence).unwrap();
    assert_eq!(evidence["post_handoff_evidence"][0]["kind"], "merged");

    // Ordinary already-merged settlement (without unresolved merge intent) uses
    // the same configured-check coverage check.
    for (label, policy, checks_met) in [
        (
            "already-merged settle_merged with missing configured check",
            (|head: &str| {
                multi_check_policy(
                    head,
                    vec![check_node("Build", Some(1), true, "SUCCESS")],
                    Some(vec![
                        json!({"context": "Build", "app": {"databaseId": 1}}),
                        json!({"context": "Test", "app": {"databaseId": 1}}),
                    ]),
                    Some(json!([])),
                )
            }) as ChecksAnswer,
            false,
        ),
        (
            "already-merged settle_merged with all configured checks covered",
            (|head: &str| {
                multi_check_policy(
                    head,
                    vec![
                        check_node("Build", Some(1), true, "SUCCESS"),
                        check_node("Test", Some(1), true, "SUCCESS"),
                    ],
                    Some(vec![
                        json!({"context": "Build", "app": {"databaseId": 1}}),
                        json!({"context": "Test", "app": {"databaseId": 1}}),
                    ]),
                    Some(json!([])),
                )
            }) as ChecksAnswer,
            true,
        ),
    ] {
        let (_sb, forge, head, _) = forge_fixture(false, false);
        forge.push_history(owed_report(&["merged", "required_checks"]));
        let policy = policy(&head);
        forge.with_state(|s| {
            s.merged = true;
            s.policies = vec![policy].into();
        });
        assert_landed(land_now(&forge), label);
        forge.assert_none(&["pr.merge"], label);
        let updates = forge.updates.lock().unwrap().clone();
        let complete = updates.iter().find(|u| u.step == Complete).unwrap();
        let evidence: Value = serde_json::from_str(&complete.evidence).unwrap();
        let kinds: Vec<&str> = evidence["post_handoff_evidence"]
            .as_array()
            .unwrap()
            .iter()
            .map(|seen| seen["kind"].as_str().unwrap())
            .collect();
        assert_eq!(
            kinds,
            if checks_met {
                vec!["merged", "required_checks"]
            } else {
                vec!["merged"]
            },
            "{label}"
        );
    }
}

fn handoff_merge_in_progress_contracts() {
    let input = json!({"max_wait_seconds": 30, "poll_interval_seconds": 5});

    // The first observation already reports the same pinned head merged.
    {
        let (_sb, forge, head, _) = forge_fixture(false, false);
        forge.job(&head, passed(1, 11));
        forge.with_state(|s| s.merge_in_progress = Some(true));
        let (result, waits) = counted_land(&forge, input.clone());
        let landed = result.expect("first read merged");
        assert_eq!(landed["phase"], "landed");
        assert_eq!(landed["evidence"]["delivery"]["head_sha"], head);
        assert!(
            waits.is_empty(),
            "a merged first read does not poll: {waits:?}"
        );
        forge.assert_sent("pr.merge", 1, "no second mutation");
        forge.assert_sent("pr.status", 2, "poll plus one observation");
        assert!(
            forge
                .steps()
                .iter()
                .any(|step| matches!(step, ResolveIntent { merged: true, .. })),
            "merged evidence resolves the intent"
        );
    }

    // A later read of the same pinned head completes the landing.
    {
        let (_sb, forge, head, _) = forge_fixture(false, false);
        forge.job(&head, passed(1, 11));
        forge.with_state(|s| {
            s.merge_in_progress = Some(false);
            s.in_progress_merged_on_read = Some(3);
        });
        let (result, waits) = counted_land(&forge, input.clone());
        let landed = result.expect("third read merged");
        assert_eq!(landed["phase"], "landed");
        assert_eq!(landed["evidence"]["delivery"]["head_sha"], head);
        assert_eq!(
            waits,
            vec![5, 5],
            "two ordinary polls before the merged read: {waits:?}"
        );
        forge.assert_sent("pr.merge", 1, "no second mutation");
        forge.assert_sent("pr.status", 4, "poll plus three observations");
    }

    // The first read is not merged, and later reads stay unmerged. The
    // ceiling holds the run and does not send another merge.
    {
        let (_sb, forge, head, _) = forge_fixture(false, false);
        forge.job(&head, passed(1, 11));
        forge.with_state(|s| s.merge_in_progress = Some(false));
        let (result, waits) = counted_land(&forge, input);
        let err = result.expect_err("observation ceiling holds");
        match err {
            OrbitError::DeliveryRefused {
                refusal: DeliveryRefusal::MergeInProgress,
                message,
                ..
            } => {
                assert!(message.contains("already in progress"), "{message}");
                assert!(message.contains("read-only observations"), "{message}");
                assert!(!message.contains("one re-read"), "{message}");
            }
            other => panic!("expected a merge-in-progress hold, got {other}"),
        }
        assert_eq!(
            waits,
            vec![5, 5],
            "two polls between three reads: {waits:?}"
        );
        forge.assert_sent("pr.merge", 1, "no second mutation");
        forge.assert_sent("pr.status", 4, "poll plus three observations");
        assert!(forge.steps().contains(&STOP));
        assert!(
            forge
                .steps()
                .iter()
                .any(|step| matches!(step, ResolveIntent { merged: false, .. })),
            "the ceiling resolves the intent as unmerged before the hold"
        );
    }

    // The landing deadline arrives before the observation ceiling. The first
    // read is unmerged and the poll wait spends the budget: the intent resolves
    // as unmerged after that read, the existing timeout stops the run, and no
    // second merge is sent.
    {
        let (_sb, forge, head, _) = forge_fixture(false, false);
        forge.job(&head, passed(1, 11));
        forge.with_state(|s| s.merge_in_progress = Some(false));
        let (result, waits) = counted_land(
            &forge,
            json!({"max_wait_seconds": 5, "poll_interval_seconds": 5}),
        );
        let err = result
            .expect_err("the landing deadline ends the observations")
            .to_string();
        assert!(
            err.contains("did not reach a merged state within 5s"),
            "{err}"
        );
        assert_eq!(waits, vec![5], "one poll spends the budget: {waits:?}");
        forge.assert_sent("pr.merge", 1, "no second mutation");
        forge.assert_sent("pr.status", 2, "poll plus one observation");
        assert!(forge.steps().contains(&STOP));
        assert!(
            forge
                .steps()
                .iter()
                .any(|step| matches!(step, ResolveIntent { merged: false, .. })),
            "the deadline resolves the intent only after an unmerged read"
        );
    }

    // The merge response uses four seconds of the five-second budget. The
    // remaining poll wait is one second, then the intent resolves as unmerged.
    {
        let (_sb, forge, head, _) = forge_fixture(false, false);
        forge.job(&head, passed(1, 11));
        let clock = Arc::new(AtomicU64::new(1_000_000));
        forge.with_state(|s| {
            s.merge_in_progress = Some(false);
            s.in_progress_clock = Some((clock.clone(), 1_004_000));
        });
        let now = clock.clone();
        let (result, waits) = with_prerequisite_clock(
            move || now.load(Ordering::SeqCst),
            |_, _| {},
            || {
                counted_land(
                    &forge,
                    json!({"max_wait_seconds": 5, "poll_interval_seconds": 5}),
                )
            },
        );
        let err = result
            .expect_err("the remaining budget ends the observations")
            .to_string();
        assert!(
            err.contains("did not reach a merged state within 5s"),
            "{err}"
        );
        assert_eq!(
            waits,
            vec![1],
            "the first status read leaves only one second in the budget: {waits:?}"
        );
        forge.assert_sent("pr.merge", 1, "no second mutation");
        forge.assert_sent("pr.status", 2, "poll plus one observation");
        assert!(forge.steps().contains(&STOP));
        assert!(
            forge
                .steps()
                .iter()
                .any(|step| matches!(step, ResolveIntent { merged: false, .. })),
            "the deadline resolves the intent after the unmerged read"
        );
    }

    // The merge answer arrives after the landing deadline has passed. The first
    // observation is still read before the intent resolves, so the unmerged
    // record rests on a read, and the run stops without waiting or merging again.
    {
        let (_sb, forge, head, _) = forge_fixture(false, false);
        forge.job(&head, passed(1, 11));
        let clock = Arc::new(AtomicU64::new(1_000_000));
        forge.with_state(|s| {
            s.merge_in_progress = Some(false);
            s.in_progress_clock = Some((clock.clone(), 2_000_000));
        });
        let now = clock.clone();
        let (result, waits) = with_prerequisite_clock(
            move || now.load(Ordering::SeqCst),
            |_, _| {},
            || {
                counted_land(
                    &forge,
                    json!({"max_wait_seconds": 5, "poll_interval_seconds": 5}),
                )
            },
        );
        let err = result
            .expect_err("the landing deadline ends the observations")
            .to_string();
        assert!(
            err.contains("did not reach a merged state within 5s"),
            "{err}"
        );
        assert!(
            waits.is_empty(),
            "no wait starts past the deadline: {waits:?}"
        );
        forge.assert_sent("pr.merge", 1, "no second mutation");
        forge.assert_sent("pr.status", 2, "the first observation is read");
        assert!(forge.steps().contains(&STOP));
        assert!(
            forge
                .steps()
                .iter()
                .any(|step| matches!(step, ResolveIntent { merged: false, .. })),
            "the intent resolves as unmerged after that read"
        );
    }
}

/// Replays both observed Formation event orders under fixed head, base and
/// branch policy (`ci (ubuntu-latest)` and `ci (macos-latest)` required,
/// `Test evidence / evidence` optional), verifies identical landing treatment
/// regardless of check completion order (including lagging BLOCKED and
/// admin-token classic protection), distinguishes optional, required and
/// review-owed checks in landing records, and preserves required/owed failure
/// refusal and single-rerun recovery.
fn optional_check_failure_is_consistent_across_event_orders_and_preserves_gating_checks() {
    let check_names = |section: &Value| -> Vec<(String, String)> {
        section["items"]
            .as_array()
            .expect("check category items")
            .iter()
            .map(|item| {
                (
                    item["name"]["value"]
                        .as_str()
                        .expect("check name")
                        .to_string(),
                    item["state"].as_str().expect("check state").to_string(),
                )
            })
            .collect()
    };
    let formation_policy = |head: &str,
                            ubuntu: (&str, &str, bool),
                            macos: (&str, &str, bool),
                            evidence: (&str, &str)|
     -> Value {
        json!({
            "pull_request": {
                "headRefOid": head,
                "commits": {"nodes": [{"commit": {
                    "oid": head,
                    "statusCheckRollup": {"contexts": {
                        "pageInfo": {"hasNextPage": false},
                        "nodes": [
                            {
                                "__typename": "CheckRun",
                                "name": "ci (ubuntu-latest)",
                                "status": ubuntu.0,
                                "conclusion": ubuntu.1,
                                "isRequired": ubuntu.2,
                                "checkSuite": {"workflowRun": {"workflow": {"name": "CI"}}}
                            },
                            {
                                "__typename": "CheckRun",
                                "name": "ci (macos-latest)",
                                "status": macos.0,
                                "conclusion": macos.1,
                                "isRequired": macos.2,
                                "checkSuite": {"workflowRun": {"workflow": {"name": "CI"}}}
                            },
                            {
                                "__typename": "CheckRun",
                                "name": "evidence",
                                "status": evidence.0,
                                "conclusion": evidence.1,
                                "isRequired": false,
                                "checkSuite": {
                                    "workflowRun": {
                                        "workflow": {"name": "Test evidence"}
                                    }
                                }
                            },
                        ]
                    }}
                }}]}
            }
        })
    };
    let formation_rest_policy = || {
        json!({
            "effective_rules": [],
            "classic_protection": {
                "required_status_checks": {
                    "checks": [
                        {"context": "ci (ubuntu-latest)", "app_id": null},
                        {"context": "ci (macos-latest)", "app_id": null},
                    ]
                }
            }
        })
    };

    // 1. Order A (optional fails while required checks are pending, rerun stays
    //    failed, then required checks succeed -> merges) vs Order B (required
    //    checks pass first, then optional fails under UNSTABLE/CLEAN -> same
    //    merge outcome, zero reruns or recovery loops).
    for (label, observations, policy_rows) in [
        (
            "optional_fails_before_required_finish",
            vec![
                json!({
                    "mergeStateStatus": "BLOCKED",
                    "statusCheckRollup": [
                        check_run("ci (ubuntu-latest)", "CI", "IN_PROGRESS", ""),
                        check_run("ci (macos-latest)", "CI", "IN_PROGRESS", ""),
                        check_run("evidence", "Test evidence", "COMPLETED", "FAILURE"),
                    ]
                }),
                json!({
                    "mergeStateStatus": "BLOCKED",
                    "statusCheckRollup": [
                        check_run("ci (ubuntu-latest)", "CI", "COMPLETED", "SUCCESS"),
                        check_run("ci (macos-latest)", "CI", "IN_PROGRESS", ""),
                        check_run("evidence", "Test evidence", "COMPLETED", "FAILURE"),
                    ]
                }),
                json!({
                    "mergeStateStatus": "UNSTABLE",
                    "statusCheckRollup": [
                        check_run("ci (ubuntu-latest)", "CI", "COMPLETED", "SUCCESS"),
                        check_run("ci (macos-latest)", "CI", "COMPLETED", "SUCCESS"),
                        check_run("evidence", "Test evidence", "COMPLETED", "FAILURE"),
                    ]
                }),
            ],
            vec![
                (("IN_PROGRESS", ""), ("IN_PROGRESS", "")),
                (("COMPLETED", "SUCCESS"), ("COMPLETED", "SUCCESS")),
            ],
        ),
        (
            "optional_fails_after_required_pass_clean",
            vec![json!({
                "mergeStateStatus": "CLEAN",
                "statusCheckRollup": [
                    check_run("ci (ubuntu-latest)", "CI", "COMPLETED", "SUCCESS"),
                    check_run("ci (macos-latest)", "CI", "COMPLETED", "SUCCESS"),
                    check_run("evidence", "Test evidence", "COMPLETED", "FAILURE"),
                ]
            })],
            vec![(("COMPLETED", "SUCCESS"), ("COMPLETED", "SUCCESS"))],
        ),
        // The status read still saw the check running; the required-check
        // read after it saw it pass, and the record says so.
        (
            "required_finishes_between_the_two_reads",
            vec![json!({
                "mergeStateStatus": "UNSTABLE",
                "statusCheckRollup": [
                    check_run("ci (ubuntu-latest)", "CI", "COMPLETED", "SUCCESS"),
                    check_run("ci (macos-latest)", "CI", "IN_PROGRESS", ""),
                    check_run("evidence", "Test evidence", "COMPLETED", "FAILURE"),
                ]
            })],
            vec![(("COMPLETED", "SUCCESS"), ("COMPLETED", "SUCCESS"))],
        ),
        (
            "lagging_blocked_after_required_pass_beside_optional_failure",
            vec![
                json!({
                    "mergeStateStatus": "BLOCKED",
                    "statusCheckRollup": [
                        check_run("ci (ubuntu-latest)", "CI", "COMPLETED", "SUCCESS"),
                        check_run("ci (macos-latest)", "CI", "COMPLETED", "SUCCESS"),
                        check_run("evidence", "Test evidence", "COMPLETED", "FAILURE"),
                    ]
                }),
                json!({
                    "mergeStateStatus": "CLEAN",
                    "statusCheckRollup": [
                        check_run("ci (ubuntu-latest)", "CI", "COMPLETED", "SUCCESS"),
                        check_run("ci (macos-latest)", "CI", "COMPLETED", "SUCCESS"),
                        check_run("evidence", "Test evidence", "COMPLETED", "FAILURE"),
                    ]
                }),
            ],
            vec![
                (("COMPLETED", "SUCCESS"), ("COMPLETED", "SUCCESS")),
                (("COMPLETED", "SUCCESS"), ("COMPLETED", "SUCCESS")),
            ],
        ),
    ] {
        let (_sb, forge, head, _) = forge_fixture(false, false);
        let policies: Vec<Value> = policy_rows
            .into_iter()
            .map(|(ubuntu, macos)| {
                formation_policy(
                    &head,
                    (ubuntu.0, ubuntu.1, true),
                    (macos.0, macos.1, true),
                    ("COMPLETED", "FAILURE"),
                )
            })
            .collect();
        forge.with_state(|s| {
            s.observations = observations.into();
            s.policies = policies.into();
            s.rest_policy = Some(formation_rest_policy());
        });
        let (result, _waits) = land_poll(&forge, 30, 5);
        let landed = result.unwrap_or_else(|e| panic!("{label}: must merge: {e}"));
        assert_eq!(landed["phase"], "landed", "{label}");
        forge.assert_none(
            &["ci.commit_jobs", "ci.rerun_failed", "pr.update_branch"],
            label,
        );
        forge.assert_sent("pr.merge", 1, label);
        let checks = &landed["evidence"]["checks"];
        assert_eq!(checks["state"], "collected", "{label}: {checks}");
        assert_eq!(checks["policy"], "branch_rules", "{label}: {checks}");
        assert_eq!(
            check_names(&checks["required"]),
            vec![
                ("ci (ubuntu-latest)".into(), "Passed".into()),
                ("ci (macos-latest)".into(), "Passed".into()),
            ],
            "{label}: {checks}"
        );
        assert!(
            check_names(&checks["review_owed"]).is_empty(),
            "{label}: {checks}"
        );
        assert_eq!(
            check_names(&checks["optional"]),
            vec![("evidence".into(), "Failed".into())],
            "{label}: {checks}"
        );
    }

    // 2. Admin-token classic protection shape: GraphQL flags every check
    //    `isRequired: false`, while `ci.current_gates` + REST classic protection
    //    require `ci (ubuntu-latest)` and `ci (macos-latest)`. Optional failure
    //    before required checks finish still waits and lands without recovery.
    {
        let label = "admin_token_classic_protection_optional_failure";
        let (_sb, forge, head, _) = forge_fixture(false, false);
        forge.with_state(|s| {
            s.observations = VecDeque::from([
                json!({
                    "mergeStateStatus": "BLOCKED",
                    "statusCheckRollup": [
                        check_run("ci (ubuntu-latest)", "CI", "IN_PROGRESS", ""),
                        check_run("ci (macos-latest)", "CI", "IN_PROGRESS", ""),
                        check_run("evidence", "Test evidence", "COMPLETED", "FAILURE"),
                    ]
                }),
                json!({
                    "mergeStateStatus": "CLEAN",
                    "statusCheckRollup": [
                        check_run("ci (ubuntu-latest)", "CI", "COMPLETED", "SUCCESS"),
                        check_run("ci (macos-latest)", "CI", "COMPLETED", "SUCCESS"),
                        check_run("evidence", "Test evidence", "COMPLETED", "FAILURE"),
                    ]
                }),
            ]);
            s.policies = VecDeque::from([
                formation_policy(
                    &head,
                    ("IN_PROGRESS", "", false),
                    ("IN_PROGRESS", "", false),
                    ("COMPLETED", "FAILURE"),
                ),
                formation_policy(
                    &head,
                    ("COMPLETED", "SUCCESS", false),
                    ("COMPLETED", "SUCCESS", false),
                    ("COMPLETED", "FAILURE"),
                ),
            ]);
            s.gates = VecDeque::from([json!({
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
            })]);
            s.rest_policy = Some(formation_rest_policy());
        });
        let (result, waits) = land_poll(&forge, 30, 5);
        let landed = result.unwrap_or_else(|e| panic!("{label}: must merge: {e}"));
        assert_eq!(landed["phase"], "landed", "{label}");
        assert_eq!(
            waits.len(),
            1,
            "{label}: waited one poll for required checks"
        );
        forge.assert_none(
            &["ci.commit_jobs", "ci.rerun_failed", "pr.update_branch"],
            label,
        );
        forge.assert_sent("pr.merge", 1, label);
        let checks = &landed["evidence"]["checks"];
        assert_eq!(
            check_names(&checks["required"]),
            vec![
                ("ci (ubuntu-latest)".into(), "Passed".into()),
                ("ci (macos-latest)".into(), "Passed".into()),
            ],
            "{label}: {checks}"
        );
        assert_eq!(
            check_names(&checks["optional"]),
            vec![("evidence".into(), "Failed".into())],
            "{label}: {checks}"
        );
    }

    // 3. Persistently BLOCKED PR where all required checks passed and only an
    //    optional check failed: stops as RequirementsUnsatisfied without
    //    running check recovery or blaming the optional check as required.
    {
        let label = "persistently_blocked_optional_only_failure";
        let (_sb, forge, head, _) = forge_fixture(false, false);
        forge.with_state(|s| {
            s.observations = VecDeque::from([json!({
                "mergeStateStatus": "BLOCKED",
                "statusCheckRollup": [
                    check_run("ci (ubuntu-latest)", "CI", "COMPLETED", "SUCCESS"),
                    check_run("ci (macos-latest)", "CI", "COMPLETED", "SUCCESS"),
                    check_run("evidence", "Test evidence", "COMPLETED", "FAILURE"),
                ]
            })]);
            s.policies = VecDeque::from([formation_policy(
                &head,
                ("COMPLETED", "SUCCESS", true),
                ("COMPLETED", "SUCCESS", true),
                ("COMPLETED", "FAILURE"),
            )]);
            s.rest_policy = Some(formation_rest_policy());
        });
        let (result, waits) = land_poll(&forge, 60, 5);
        let err = result.expect_err("persistently BLOCKED must stop");
        assert!(
            matches!(
                err,
                OrbitError::DeliveryRefused {
                    refusal: DeliveryRefusal::RequirementsUnsatisfied,
                    ..
                }
            ),
            "{label}: {err}"
        );
        assert_eq!(waits.len(), 4, "{label}: bounded lagging grace then stop");
        forge.assert_none(
            &[
                "ci.commit_jobs",
                "ci.rerun_failed",
                "pr.update_branch",
                "pr.merge",
            ],
            label,
        );
        forge.assert_step(STOP, label);
        let ev = evidence_of(&forge);
        let reason = ev["reason"]["value"].as_str().unwrap();
        assert!(
            reason.contains("only optional check(s) failed: Test evidence / evidence"),
            "{label}: {reason}"
        );
        let checks = &ev["observation"]["checks"];
        assert_eq!(
            check_names(&checks["required"]),
            vec![
                ("ci (ubuntu-latest)".into(), "Passed".into()),
                ("ci (macos-latest)".into(), "Passed".into()),
            ],
            "{label}: {checks}"
        );
        assert_eq!(
            check_names(&checks["optional"]),
            vec![("evidence".into(), "Failed".into())],
            "{label}: {checks}"
        );
    }

    // A later poll reuses the first required-check answer while one check is
    // still pending. The status read is the newer one then, and the record
    // follows it.
    {
        let label = "a_reused_required_read_is_the_older_one";
        let (_sb, forge, head, _) = forge_fixture(false, false);
        let blocked = |ubuntu: (&str, &str)| {
            json!({
                "mergeStateStatus": "BLOCKED",
                "statusCheckRollup": [
                    check_run("ci (ubuntu-latest)", "CI", ubuntu.0, ubuntu.1),
                    check_run("ci (macos-latest)", "CI", "IN_PROGRESS", ""),
                ]
            })
        };
        forge.with_state(|s| {
            s.observations = VecDeque::from([
                blocked(("IN_PROGRESS", "")),
                blocked(("COMPLETED", "SUCCESS")),
            ]);
            s.policies = VecDeque::from([formation_policy(
                &head,
                ("IN_PROGRESS", "", true),
                ("IN_PROGRESS", "", true),
                ("COMPLETED", "SUCCESS"),
            )]);
            s.rest_policy = Some(formation_rest_policy());
        });
        let (result, _waits) = land_poll(&forge, 10, 5);
        result.expect_err("a check that stays pending ends the wait");
        forge.assert_sent("pr.required_checks", 1, label);
        let observation = evidence_of(&forge)["observation"].clone();
        assert_eq!(
            observation["required_checks"]["reused"], true,
            "{label}: {observation}"
        );
        let checks = &observation["checks"];
        assert_eq!(
            check_names(&checks["required"]),
            vec![
                ("ci (ubuntu-latest)".into(), "Passed".into()),
                ("ci (macos-latest)".into(), "Pending".into()),
            ],
            "{label}: {checks}"
        );
    }

    // Two apps report a check under one name, and only the first is required.
    // The required-checks read says which is which, also where the status read
    // names no app: the required one passed, so the landing goes on and the
    // other's failure is recorded as optional.
    for (label, apps_reported) in [
        ("same_name_from_an_optional_app", true),
        ("same_name_with_apps_only_in_the_required_read", false),
    ] {
        let (_sb, forge, head, _) = forge_fixture(false, false);
        let done = ("COMPLETED", "SUCCESS", true);
        let mut policy = formation_policy(&head, done, done, ("COMPLETED", "FAILURE"));
        let commit = &mut policy["pull_request"]["commits"]["nodes"][0]["commit"];
        commit["statusCheckRollup"]["contexts"]["nodes"] = json!([
            check_node("Test", Some(1), true, "SUCCESS"),
            check_node("Test", Some(2), false, "FAILURE"),
        ]);
        let reported = |app: u64, conclusion: &str| {
            let mut row = check_run("Test", "CI", "COMPLETED", conclusion);
            if apps_reported {
                row["checkSuite"] = json!({"app": {"databaseId": app}});
            }
            row
        };
        forge.with_state(|s| {
            s.observations = VecDeque::from([json!({
                "mergeStateStatus": "UNSTABLE",
                "statusCheckRollup": [reported(1, "SUCCESS"), reported(2, "FAILURE")],
            })]);
            s.policies = VecDeque::from([policy]);
            s.rest_policy = Some(json!({
                "effective_rules": [],
                "classic_protection": {
                    "required_status_checks": {"checks": [{"context": "Test", "app_id": 1}]}
                }
            }));
        });
        let (result, _waits) = land_poll(&forge, 30, 5);
        let landed = result.unwrap_or_else(|e| panic!("{label}: must merge: {e}"));
        let checks = &landed["evidence"]["checks"];
        for (category, app, state) in [("required", 1, "Passed"), ("optional", 2, "Failed")] {
            let entries = checks[category]["items"].as_array().expect("entries");
            assert_eq!(entries.len(), 1, "{label} {category}: {checks}");
            assert_eq!(entries[0]["app_id"], app, "{label} {category}: {checks}");
            assert_eq!(entries[0]["state"], state, "{label} {category}: {checks}");
        }
        forge.assert_sent("pr.merge", 1, label);
    }

    // The same on a lagging BLOCKED status, which names no app: the other
    // app's failure starts no recovery, and the landing goes on when GitHub
    // catches up. When the required app's check failed, it still gates.
    for (label, required_conclusion) in [
        ("optional_app_failed_on_a_blocked_head", "SUCCESS"),
        ("required_app_failed_on_a_blocked_head", "FAILURE"),
    ] {
        let (_sb, forge, head, base) = forge_fixture(false, false);
        forge.job(&head, failed(1, 11, CANDIDATE_ERROR));
        forge.job(&base, passed(2, 21));
        forge.set_after_rerun(failed(1, 12, CANDIDATE_ERROR));
        let done = ("COMPLETED", "SUCCESS", true);
        let mut policy = formation_policy(&head, done, done, ("COMPLETED", "FAILURE"));
        let commit = &mut policy["pull_request"]["commits"]["nodes"][0]["commit"];
        commit["statusCheckRollup"]["contexts"]["nodes"] = json!([
            check_node("Test", Some(1), true, required_conclusion),
            check_node("Test", Some(2), false, "FAILURE"),
        ]);
        let observed = |merge_state: &str| {
            json!({
                "mergeStateStatus": merge_state,
                "statusCheckRollup": [
                    check_run("Test", "CI", "COMPLETED", required_conclusion),
                    check_run("Test", "CI", "COMPLETED", "FAILURE"),
                ],
            })
        };
        forge.with_state(|s| {
            s.observations = VecDeque::from([observed("BLOCKED"), observed("UNSTABLE")]);
            s.policies = VecDeque::from([policy]);
            s.rest_policy = Some(json!({
                "effective_rules": [],
                "classic_protection": {
                    "required_status_checks": {"checks": [{"context": "Test", "app_id": 1}]}
                }
            }));
        });
        let (result, _waits) = land_poll(&forge, 30, 5);
        if required_conclusion == "SUCCESS" {
            result.unwrap_or_else(|e| panic!("{label}: must merge: {e}"));
            forge.assert_none(NO_RERUN_OR_UPDATE, label);
            forge.assert_sent("pr.merge", 1, label);
        } else {
            let error = result.expect_err(label).to_string();
            assert!(error.contains("Test"), "{label}: {error}");
            forge.assert_none(&["pr.merge"], label);
        }
    }

    // 4. Still-failing required check beside an optional failure: preserves the
    //    required gate, classifies and requeues only on the required check, and
    //    distinguishes required vs optional in the refusal record.
    {
        let label = "still_failing_required_check_beside_optional_failure";
        let (_sb, forge, head, base) = forge_fixture(false, false);
        forge.job(&head, failed(1, 11, CANDIDATE_ERROR));
        forge.job(&base, passed(2, 21));
        forge.set_after_rerun(failed(1, 12, CANDIDATE_ERROR));
        forge.with_state(|s| {
            s.observations = VecDeque::from([json!({
                "mergeStateStatus": "BLOCKED",
                "statusCheckRollup": [
                    check_run("clippy", "CI", "COMPLETED", "FAILURE"),
                    check_run("evidence", "Test evidence", "COMPLETED", "FAILURE"),
                ]
            })]);
            s.policies = VecDeque::from([json!({
                "pull_request": {
                    "headRefOid": head,
                    "commits": {"nodes": [{"commit": {
                        "oid": head,
                        "statusCheckRollup": {"contexts": {
                            "pageInfo": {"hasNextPage": false},
                            "nodes": [
                                {
                                    "__typename": "CheckRun",
                                    "name": "clippy",
                                    "status": "COMPLETED",
                                    "conclusion": "FAILURE",
                                    "isRequired": true,
                                    "checkSuite": {"workflowRun": {"workflow": {"name": "CI"}}}
                                },
                                {
                                    "__typename": "CheckRun",
                                    "name": "evidence",
                                    "status": "COMPLETED",
                                    "conclusion": "FAILURE",
                                    "isRequired": false,
                                    "checkSuite": {
                                    "workflowRun": {
                                        "workflow": {"name": "Test evidence"}
                                    }
                                }
                                },
                            ]
                        }}
                    }}]}
                }
            })]);
        });
        let err = land_now(&forge).expect_err("failed required check must not merge");
        assert!(
            matches!(
                err,
                OrbitError::DeliveryRefused {
                    refusal: DeliveryRefusal::LandingRepairRequeue,
                    ..
                }
            ),
            "{label}: {err}"
        );
        forge.assert_sent("ci.rerun_failed", 1, label);
        forge.assert_none(&["pr.merge", "pr.update_branch"], label);
        forge.assert_step(StopForRequeue, label);
        let ev = evidence_of(&forge);
        let checks = &ev["observation"]["checks"];
        assert_eq!(
            check_names(&checks["required"]),
            vec![("clippy".into(), "Failed".into())],
            "{label}: {checks}"
        );
        assert!(check_names(&checks["review_owed"]).is_empty());
        assert_eq!(
            check_names(&checks["optional"]),
            vec![("evidence".into(), "Failed".into())],
            "{label}: {checks}"
        );
    }

    // 5. Review-owed check failure beside passing required checks and an
    //    optional failure (under both BLOCKED and CLEAN): preserves the owed
    //    gate, requeues on the owed check, and distinguishes all three
    //    categories in the refusal record.
    for merge_state in ["BLOCKED", "CLEAN"] {
        let label = format!("owed_check_failure_beside_optional_{merge_state}");
        let (_sb, mut forge, head, base) = forge_fixture(false, false);
        forge.context.owed_hosted_checks = vec!["CI / clippy".into()];
        forge.job(&head, failed(1, 11, CANDIDATE_ERROR));
        forge.job(&base, passed(2, 21));
        forge.set_after_rerun(failed(1, 12, CANDIDATE_ERROR));
        forge.with_state(|s| {
            s.observations = VecDeque::from([json!({
                "mergeStateStatus": merge_state,
                "statusCheckRollup": [
                    check_run("ci (ubuntu-latest)", "CI", "COMPLETED", "SUCCESS"),
                    check_run("clippy", "CI", "COMPLETED", "FAILURE"),
                    check_run("evidence", "Test evidence", "COMPLETED", "FAILURE"),
                ]
            })]);
            s.policies = VecDeque::from([json!({
                "pull_request": {
                    "headRefOid": head,
                    "commits": {"nodes": [{"commit": {
                        "oid": head,
                        "statusCheckRollup": {"contexts": {
                            "pageInfo": {"hasNextPage": false},
                            "nodes": [
                                {
                                    "__typename": "CheckRun",
                                    "name": "ci (ubuntu-latest)",
                                    "status": "COMPLETED",
                                    "conclusion": "SUCCESS",
                                    "isRequired": true,
                                    "checkSuite": {"workflowRun": {"workflow": {"name": "CI"}}}
                                },
                                {
                                    "__typename": "CheckRun",
                                    "name": "clippy",
                                    "status": "COMPLETED",
                                    "conclusion": "FAILURE",
                                    "isRequired": false,
                                    "checkSuite": {"workflowRun": {"workflow": {"name": "CI"}}}
                                },
                                {
                                    "__typename": "CheckRun",
                                    "name": "evidence",
                                    "status": "COMPLETED",
                                    "conclusion": "FAILURE",
                                    "isRequired": false,
                                    "checkSuite": {
                                    "workflowRun": {
                                        "workflow": {"name": "Test evidence"}
                                    }
                                }
                                },
                            ]
                        }}
                    }}]}
                }
            })]);
        });
        let err = land_now(&forge).expect_err("failed owed check must not merge");
        assert!(
            matches!(
                err,
                OrbitError::DeliveryRefused {
                    refusal: DeliveryRefusal::LandingRepairRequeue,
                    ..
                }
            ),
            "{label}: {err}"
        );
        forge.assert_sent("ci.rerun_failed", 1, &label);
        forge.assert_none(&["pr.merge", "pr.update_branch"], &label);
        forge.assert_step(StopForRequeue, &label);
        let ev = evidence_of(&forge);
        let checks = &ev["observation"]["checks"];
        assert_eq!(
            check_names(&checks["required"]),
            vec![("ci (ubuntu-latest)".into(), "Passed".into())],
            "{label}: {checks}"
        );
        assert_eq!(
            check_names(&checks["review_owed"]),
            vec![("clippy".into(), "Failed".into())],
            "{label}: {checks}"
        );
        assert_eq!(
            check_names(&checks["optional"]),
            vec![("evidence".into(), "Failed".into())],
            "{label}: {checks}"
        );
    }

    // 6. Successful recovery of a failed required check (and separately a
    //    failed review-owed check) while an optional check remains failed:
    //    reruns once, avoids extra reruns or recovery loops, merges, and
    //    distinguishes all check categories in the landing completion record.
    for owed_only in [false, true] {
        let label = pick(
            owed_only,
            "successful_owed_recovery_beside_optional_failure",
            "successful_required_recovery_beside_optional_failure",
        );
        let (_sb, mut forge, head, _) = forge_fixture(false, false);
        if owed_only {
            forge.context.owed_hosted_checks = vec!["CI / clippy".into()];
        }
        forge.job(&head, failed(1, 11, NETWORK_FLAKE));
        forge.set_after_rerun(passed(1, 12));
        forge.with_state(|s| {
            s.observations = VecDeque::from([
                json!({
                    "mergeStateStatus": pick(owed_only, "CLEAN", "BLOCKED"),
                    "statusCheckRollup": [
                        check_run("ci (ubuntu-latest)", "CI", "COMPLETED", "SUCCESS"),
                        check_run("clippy", "CI", "COMPLETED", "FAILURE"),
                        check_run("evidence", "Test evidence", "COMPLETED", "FAILURE"),
                    ]
                }),
                json!({
                    "mergeStateStatus": "UNSTABLE",
                    "statusCheckRollup": [
                        check_run("ci (ubuntu-latest)", "CI", "COMPLETED", "SUCCESS"),
                        check_run("clippy", "CI", "COMPLETED", "SUCCESS"),
                        check_run("evidence", "Test evidence", "COMPLETED", "FAILURE"),
                    ]
                }),
            ]);
            s.policies = VecDeque::from([
                json!({
                    "pull_request": {
                        "headRefOid": head,
                        "commits": {"nodes": [{"commit": {
                            "oid": head,
                            "statusCheckRollup": {"contexts": {
                                "pageInfo": {"hasNextPage": false},
                                "nodes": [
                                    {
                                        "__typename": "CheckRun",
                                        "name": "ci (ubuntu-latest)",
                                        "status": "COMPLETED",
                                        "conclusion": "SUCCESS",
                                        "isRequired": true,
                                        "checkSuite": {"workflowRun": {"workflow": {"name": "CI"}}}
                                    },
                                    {
                                        "__typename": "CheckRun",
                                        "name": "clippy",
                                        "status": "COMPLETED",
                                        "conclusion": "FAILURE",
                                        "isRequired": !owed_only,
                                        "checkSuite": {"workflowRun": {"workflow": {"name": "CI"}}}
                                    },
                                    {
                                        "__typename": "CheckRun",
                                        "name": "evidence",
                                        "status": "COMPLETED",
                                        "conclusion": "FAILURE",
                                        "isRequired": false,
                                        "checkSuite": {
                                    "workflowRun": {
                                        "workflow": {"name": "Test evidence"}
                                    }
                                }
                                    },
                                ]
                            }}
                        }}]}
                    }
                }),
                json!({
                    "pull_request": {
                        "headRefOid": head,
                        "commits": {"nodes": [{"commit": {
                            "oid": head,
                            "statusCheckRollup": {"contexts": {
                                "pageInfo": {"hasNextPage": false},
                                "nodes": [
                                    {
                                        "__typename": "CheckRun",
                                        "name": "ci (ubuntu-latest)",
                                        "status": "COMPLETED",
                                        "conclusion": "SUCCESS",
                                        "isRequired": true,
                                        "checkSuite": {"workflowRun": {"workflow": {"name": "CI"}}}
                                    },
                                    {
                                        "__typename": "CheckRun",
                                        "name": "clippy",
                                        "status": "COMPLETED",
                                        "conclusion": "SUCCESS",
                                        "isRequired": !owed_only,
                                        "checkSuite": {"workflowRun": {"workflow": {"name": "CI"}}}
                                    },
                                    {
                                        "__typename": "CheckRun",
                                        "name": "evidence",
                                        "status": "COMPLETED",
                                        "conclusion": "FAILURE",
                                        "isRequired": false,
                                        "checkSuite": {
                                    "workflowRun": {
                                        "workflow": {"name": "Test evidence"}
                                    }
                                }
                                    },
                                ]
                            }}
                        }}]}
                    }
                }),
            ]);
        });
        let (result, _waits) = land_poll(&forge, 30, 5);
        let landed = result.unwrap_or_else(|e| panic!("{label}: recovery must merge: {e}"));
        assert_eq!(landed["phase"], "landed", "{label}");
        forge.assert_sent("ci.rerun_failed", 1, label);
        forge.assert_sent("pr.merge", 1, label);
        forge.assert_none(&["pr.update_branch"], label);
        assert!(
            landed["evidence"]["check_recovery"]
                .as_array()
                .is_some_and(|actions| actions.len() == 1),
            "{label}: {landed}"
        );
        let checks = &landed["evidence"]["checks"];
        assert_eq!(checks["state"], "collected", "{label}: {checks}");
        assert_eq!(
            check_names(&checks["optional"]),
            vec![("evidence".into(), "Failed".into())],
            "{label}: {checks}"
        );
        if owed_only {
            assert_eq!(
                check_names(&checks["required"]),
                vec![("ci (ubuntu-latest)".into(), "Passed".into())],
                "{label}: {checks}"
            );
            assert_eq!(
                check_names(&checks["review_owed"]),
                vec![("clippy".into(), "Passed".into())],
                "{label}: {checks}"
            );
        } else {
            assert_eq!(
                check_names(&checks["required"]),
                vec![
                    ("ci (ubuntu-latest)".into(), "Passed".into()),
                    ("clippy".into(), "Passed".into()),
                ],
                "{label}: {checks}"
            );
            assert!(
                check_names(&checks["review_owed"]).is_empty(),
                "{label}: {checks}"
            );
        }
    }
}
