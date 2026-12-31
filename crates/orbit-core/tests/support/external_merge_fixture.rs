//! Shared fixture for the external-merge settlement scenarios in the
//! `runtime` integration binary: a fake forge, the owner fixture that
//! drives claims and handoffs through the owner's own mutations, the
//! sweep tick, and the git helpers for a stopped handoff's revisions.
//! Used by `task_external_merge` and its submodules.

use chrono::Utc;
use orbit_common::OrbitError;
use orbit_core::app::review::{DistributedClaimState, ExpectedCandidate};
use orbit_core::app::routine::{DiscoveredWorkspaces, RoutineWorkspaceProvider};
use orbit_core::app::routine::{RoutineMachineIdentity, SweepOptions, SweepOutcome};
use orbit_core::app::task::EXTERNAL_MERGE_SETTLED_EVENT;
use orbit_core::app::task::TaskAddParams;
use orbit_core::app::task::{self, ExternalMergeSettlement};
use orbit_core::runtime::Run;
use orbit_core::runtime::task_pr_forge::{
    BaseCiRun, ForgeMergeBase, ForgePullRequest, LeasePullRequest, MergedPullRequest,
    PullRequestBlockers, PullRequestIdentity, PullRequestMergeOutcome, TaskPrForge,
};
use orbit_engine::TaskAutomationUpdate;
use orbit_engine::{ReviewGate, RunLifecycle};
use orbit_store::contract::{
    AdmissionIdentity, AdmissionLookup, AdmissionOrdering, AdmissionRunContext,
    AdmissionShipContract, ClaimEvidence, ClaimInvocation, ClaimMutation, ClaimRun,
    ExecutionClaimPhase, ExecutionLocation, HandoffObservation,
};
use orbit_store::maintenance::task_registry::{TaskRegistryStore, task_registry_path};
use orbit_store::{AdmissionCall, TaskCoordination};
use orbit_types::task::ExternalRef;
use orbit_types::task::{TaskComplexity, TaskDecision, TaskHistoryEntry, TaskStatus};
use orbit_types::workflow::automation::SourceRevision;
use orbit_types::workflow::handoff::{
    HandoffCandidate, HandoffDelivery, HandoffReview, HandoffReviewDisposition, TaskHandoff,
};
use orbit_types::workflow::{
    COMPLETION_HELD_EVENT, CompletionHold, OwedCriterion, POST_DEPLOY_OWED_EVENT, PostDeployOwed,
    ReviewTiming, UnmetCriterion,
};
use orbit_types::workspace::{Workspace, WorkspaceStatus};
use serde_json::{Value, json};
use std::collections::{BTreeMap, VecDeque};
use std::path::Path;
use std::sync::{Arc, Mutex};
use tempfile::TempDir;

pub(crate) const BOT: &str = "orbit-bot";

pub(crate) const MERGE_COMMIT: &str = "03f7af7d6a1b2c3d4e5f60718293a4b5c6d7e8f9";

/// The owner policy a `done` claim contract names, which acceptance matches
/// against the owner's observed completion authority.
pub(crate) const COMPLETION_POLICY: &str = "workspace-config:workflow.distributed_completion";

/// The branch a claimed handoff lands on, unlike the workspace base branch.
pub(crate) const LANDING: &str = "release-landing";

/// The follower's machine ID, shaped as a real one: the owner writes its
/// handoff records under it, and only a machine ID reads back as automation.
const FOLLOWER_ID: &str = "hm_follower";

/// How far a claimed handoff's completion authority got.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Authority {
    Unapproved,      // `review` contract: awaits approval
    Authorized,      // `done` contract: owner's landing job carries it
    Dispatched,      // an active owner landing for a real published candidate
    Stopped,         // landing stopped, claim still holds authority
    ApprovedStopped, // `review` contract: operator approved, then the landing stopped
    Revoked,         // stopped, then operator-revoked
    RevokedWhileDispatched,
}

impl Authority {
    /// The landing stopped with completion authority intact, at a real
    /// candidate.
    pub(crate) fn stopped(self) -> bool {
        matches!(self, Self::Stopped | Self::ApprovedStopped)
    }
}

/// A claimed delivery the owner accepted as a typed handoff.
pub(crate) struct Handoff {
    pub(crate) task: String,
    pub(crate) claim_id: String,
    pub(crate) handoff_id: String,
}

/// GitHub mergeability answers a landing read can return.
#[derive(Clone, Copy)]
pub(crate) enum MergeabilityAnswer {
    Unknown,
    Conflicting,
    Mergeable,
}

pub(crate) const LAND_PR: u64 = 8801;

pub(crate) const LAND_HEAD: &str = "0dbd8e2000000000000000000000000000000000";

/// Bounds a runaway mergeability loop. Each landing attempt also rereads the
/// judged base immediately before its merge.
pub(crate) const LAND_READ_CAP: u32 = 12;

#[derive(Default)]
pub(crate) struct ForgeState {
    pub(crate) fail_merged: bool,
    /// Merged-pull-request reads still to fail before the forge recovers.
    pub(crate) failing_merged_reads: u32,
    pub(crate) recent: Vec<MergedPullRequest>,
    pub(crate) older: BTreeMap<u64, MergedPullRequest>,
    pub(crate) unmerged: BTreeMap<u64, &'static str>,
    pub(crate) closed: Vec<u64>,
    pub(crate) open: BTreeMap<u64, ForgePullRequest>,
    pub(crate) closure_comments: BTreeMap<u64, String>,
    pub(crate) land_pull: Option<ForgePullRequest>,
    pub(crate) land_base: String,
    pub(crate) base_answers: VecDeque<String>,
    pub(crate) answers: VecDeque<MergeabilityAnswer>,
    pub(crate) repeat: Option<MergeabilityAnswer>,
    pub(crate) reads: u32,
    pub(crate) merged_list_reads: u32,
    pub(crate) merged_single_reads: u32,
    /// Runs once, during the next by-number merged read: what another writer
    /// does between that read and the caller's write lock.
    pub(crate) during_merged_read: Option<Box<dyn FnOnce() + Send>>,
    /// Runs once, during the next read of a merged head's checks: what another
    /// writer does between a settlement's evidence read and its write.
    pub(crate) during_checks_read: Option<Box<dyn FnOnce() + Send>>,
    pub(crate) merged_check_reads: u32,
    /// The head reports no required check run at all.
    pub(crate) no_required_checks: bool,
    /// Required checks the scripted head reports as failed, and per-read overrides.
    pub(crate) failed_checks: Vec<String>,
    pub(crate) failed_check_answers: VecDeque<Vec<String>>,
    pub(crate) missing_checks: Vec<String>,
    pub(crate) inconclusive_checks: Vec<String>,
    pub(crate) requires_status_checks: Option<bool>,
    pub(crate) coverage: Option<(String, Vec<String>)>,
    /// The base CI runs the forge lists, and each commit and branch asked for.
    pub(crate) base_ci: Vec<BaseCiRun>,
    pub(crate) base_ci_reads: Vec<(String, String)>,
    /// Required checks the scripted head reports as pending, and per-read overrides.
    pub(crate) pending_checks: Vec<String>,
    pub(crate) pending_check_answers: VecDeque<Vec<String>>,
    /// Per-read overrides for passed required checks when non-empty.
    pub(crate) passed_check_answers: VecDeque<Vec<String>>,
    /// The scripted head's SHA once a test moves it; `LAND_HEAD` otherwise.
    pub(crate) head: Option<String>,
    pub(crate) head_answers: VecDeque<String>,
    /// The judged base each `pull_request_blockers` read reports, in order;
    /// `judged_merge_base` once exhausted.
    pub(crate) merge_base_answers: VecDeque<ForgeMergeBase>,
    /// Refusal reason returned by `merge_pull_request` instead of merging.
    pub(crate) merge_refusal: Option<String>,
    /// Reason `merge_pull_request` reports that no merge request was sent.
    pub(crate) merge_not_sent: Option<String>,
    /// Error returned by `merge_pull_request` instead of merging.
    pub(crate) merge_error: Option<String>,
    pub(crate) merges: Vec<(u64, String)>,
    pub(crate) landed: Option<MergedPullRequest>,
    /// The identity the forge answers for a pull request an operator links
    /// by hand; a number with none is one the forge cannot identify.
    pub(crate) identities: BTreeMap<u64, PullRequestIdentity>,
    /// Every label request, as `+<number> <label>` or `-<number> <label>`.
    pub(crate) label_requests: Vec<String>,
    /// Reason the forge refuses every label request.
    pub(crate) label_refusal: Option<String>,
    /// The required-check answer for a merged pull request's head; a number
    /// with none has no check evidence matching its merge.
    pub(crate) merged_checks: BTreeMap<u64, PullRequestBlockers>,
}

impl ForgeState {
    /// Whether this merged-pull-request read fails, spending one scripted
    /// failure.
    fn fails_merged_read(&mut self) -> bool {
        if self.failing_merged_reads > 0 {
            self.failing_merged_reads -= 1;
            return true;
        }
        self.fail_merged
    }
}

#[derive(Default, Clone)]
pub(crate) struct FakeForge(pub(crate) Arc<Mutex<ForgeState>>);

impl FakeForge {
    pub(crate) fn merged(
        number: u64,
        head: String,
        body: String,
        author: &str,
        base: &str,
    ) -> MergedPullRequest {
        MergedPullRequest {
            pull: ForgePullRequest {
                number,
                head_branch: head,
                body,
                author: author.into(),
            },
            url: format!("https://github.com/owner/repo/pull/{number}"),
            base_branch: base.into(),
            head_sha: "0dbd8e2000000000000000000000000000000000".into(),
            merge_commit: MERGE_COMMIT.into(),
            merged_at: Utc::now(),
        }
    }

    pub(crate) fn script_land(
        &self,
        task: &str,
        base: &str,
        answers: &[MergeabilityAnswer],
        repeat: MergeabilityAnswer,
    ) {
        let mut state = self.0.lock().unwrap();
        state.land_pull = Some(ForgePullRequest {
            number: LAND_PR,
            head_branch: format!("orbit/{task}-47642870"),
            body: format!("Delivers {task}.\n\nOrbit run jrun-1"),
            author: BOT.into(),
        });
        state.land_base = base.into();
        state.requires_status_checks = Some(true);
        state.base_answers.clear();
        state.answers = VecDeque::from(answers.to_vec());
        state.repeat = Some(repeat);
    }

    /// Script the base branches returned by successive `lease_pull_request`
    /// reads, falling back to `fallback` once exhausted.
    pub(crate) fn script_base_answers(&self, bases: &[&str], fallback: &str) {
        let mut state = self.0.lock().unwrap();
        state.base_answers = bases.iter().map(|base| (*base).to_string()).collect();
        state.land_base = fallback.to_string();
    }

    /// Whether the scripted head reports no required check run.
    pub(crate) fn report_no_required_checks(&self, absent: bool) {
        self.0.lock().unwrap().no_required_checks = absent;
    }

    /// The required checks the scripted head reports as failed; empty clears them.
    pub(crate) fn report_failed_checks(&self, names: &[&str]) {
        self.0.lock().unwrap().failed_checks =
            names.iter().map(|name| (*name).to_string()).collect();
    }

    /// Move the scripted pull request's head to `head`.
    pub(crate) fn move_head(&self, head: &str) {
        self.0.lock().unwrap().head = Some(head.to_string());
    }

    /// Script the pending required checks returned by successive
    /// `pull_request_blockers` reads, falling back to `fallback`.
    pub(crate) fn script_pending_checks(&self, per_read: &[&[&str]], fallback: &[&str]) {
        let mut state = self.0.lock().unwrap();
        state.pending_check_answers = per_read
            .iter()
            .map(|checks| checks.iter().map(|name| (*name).to_string()).collect())
            .collect();
        state.pending_checks = fallback.iter().map(|name| (*name).to_string()).collect();
    }

    /// Script the failed required checks returned by successive
    /// `pull_request_blockers` reads, falling back to `fallback`.
    pub(crate) fn script_failed_checks(&self, per_read: &[&[&str]], fallback: &[&str]) {
        let mut state = self.0.lock().unwrap();
        state.failed_check_answers = per_read
            .iter()
            .map(|checks| checks.iter().map(|name| (*name).to_string()).collect())
            .collect();
        state.failed_checks = fallback.iter().map(|name| (*name).to_string()).collect();
    }

    /// Script the passed required checks returned by successive
    /// `pull_request_blockers` reads.
    pub(crate) fn script_passed_checks(&self, per_read: &[&[&str]]) {
        self.0.lock().unwrap().passed_check_answers = per_read
            .iter()
            .map(|checks| checks.iter().map(|name| (*name).to_string()).collect())
            .collect();
    }

    /// Script the head SHAs returned by successive `pull_request_blockers`
    /// reads, falling back to `fallback` once exhausted.
    pub(crate) fn script_head_answers(&self, heads: &[&str], fallback: &str) {
        let mut state = self.0.lock().unwrap();
        state.head_answers = heads.iter().map(|head| (*head).to_string()).collect();
        state.head = Some(fallback.to_string());
    }

    /// Script the base successive `pull_request_blockers` reads report,
    /// falling back to `judged_merge_base` once exhausted.
    pub(crate) fn script_merge_base_answers(&self, bases: Vec<ForgeMergeBase>) {
        self.0.lock().unwrap().merge_base_answers = bases.into();
    }

    /// Configure `merge_pull_request` to return a forge refusal reason, or
    /// `None` to allow merges.
    pub(crate) fn refuse_merge(&self, reason: Option<&str>) {
        self.0.lock().unwrap().merge_refusal = reason.map(str::to_string);
    }

    /// Configure `merge_pull_request` to report that no request was sent, as a
    /// failed pre-send read or audit does, or `None` to allow merges.
    pub(crate) fn not_send_merge(&self, reason: Option<&str>) {
        self.0.lock().unwrap().merge_not_sent = reason.map(str::to_string);
    }

    /// Error `merge_pull_request` returns instead of merging, or `None` to
    /// allow a merge unless a refusal is configured.
    pub(crate) fn fail_merge(&self, error: Option<&str>) {
        self.0.lock().unwrap().merge_error = error.map(str::to_string);
    }

    /// Forget blocker reads so another pass can judge mergeability. A clock
    /// tick is a new process; the read cap is not.
    pub(crate) fn reset_blockers_reads(&self) {
        self.0.lock().unwrap().reads = 0;
    }

    /// Fail the next `count` merged-pull-request reads, as a forge outage
    /// that recovers would.
    pub(crate) fn fail_merged_reads(&self, count: u32) {
        self.0.lock().unwrap().failing_merged_reads = count;
    }

    /// The label requests since the last call.
    pub(crate) fn take_label_requests(&self) -> Vec<String> {
        std::mem::take(&mut self.0.lock().unwrap().label_requests)
    }

    pub(crate) fn reads(&self) -> u32 {
        self.0.lock().unwrap().reads
    }

    pub(crate) fn merged_list_reads(&self) -> u32 {
        self.0.lock().unwrap().merged_list_reads
    }

    pub(crate) fn merged_single_reads(&self) -> u32 {
        self.0.lock().unwrap().merged_single_reads
    }

    pub(crate) fn merges(&self) -> Vec<(u64, String)> {
        self.0.lock().unwrap().merges.clone()
    }

    pub(crate) fn blockers(pull: ForgePullRequest, conflicting: bool) -> PullRequestBlockers {
        PullRequestBlockers {
            pull,
            head_sha: LAND_HEAD.into(),
            conflicting,
            passed_required_checks: vec!["Test".into()],
            requires_status_checks: Some(true),
            merge_base: Some(judged_merge_base()),
            ..PullRequestBlockers::default()
        }
    }

    /// A delivery PR of `task_id`, merged into `base` by `author`.
    pub(crate) fn merge_recent(&self, number: u64, task_id: &str, author: &str, base: &str) {
        self.0.lock().unwrap().recent.push(Self::merged(
            number,
            format!("orbit/{task_id}-47642870"),
            format!("Delivers {task_id}.\n\nOrbit run jrun-1"),
            author,
            base,
        ));
    }

    fn label_request(&self, request: String) -> Result<(), OrbitError> {
        let mut state = self.0.lock().unwrap();
        state.label_requests.push(request);
        match state.label_refusal.clone() {
            Some(reason) => Err(OrbitError::Execution(reason)),
            None => Ok(()),
        }
    }
}

impl TaskPrForge for FakeForge {
    fn base_ci_runs(
        &self,
        _: &Path,
        merge_commit: &str,
        landing_branch: &str,
    ) -> Result<Option<Vec<BaseCiRun>>, OrbitError> {
        let mut state = self.0.lock().unwrap();
        state
            .base_ci_reads
            .push((merge_commit.into(), landing_branch.into()));
        Ok(Some(state.base_ci.clone()))
    }

    fn hosted_bubblewrap_tests(
        &self,
        _: &Path,
        number: u64,
        head: &str,
        _final_pass: bool,
    ) -> Result<Option<orbit_types::workflow::ObservedEvidence>, OrbitError> {
        assert_eq!(number, LAND_PR);
        Ok(self
            .0
            .lock()
            .unwrap()
            .coverage
            .as_ref()
            .filter(|(sha, _)| sha == head)
            .map(|(_, tests)| {
                let mut evidence = orbit_types::workflow::ObservedEvidence::new(
                    orbit_types::workflow::PostHandoffEvidence::BubblewrapTests,
                    format!("hosted Linux CI passed on head {head}"),
                );
                evidence.bubblewrap_tests.clone_from(tests);
                evidence
            }))
    }

    fn open_pull_requests(&self, _: &Path) -> Result<Vec<ForgePullRequest>, OrbitError> {
        let state = self.0.lock().unwrap();
        let mut pulls: Vec<_> = state.open.values().cloned().collect();
        if state.landed.is_none() {
            pulls.extend(state.land_pull.clone());
        }
        Ok(pulls)
    }

    fn lease_pull_request(
        &self,
        _: &Path,
        binding: &str,
    ) -> Result<Option<LeasePullRequest>, OrbitError> {
        let mut state = self.0.lock().unwrap();
        let base_branch = state
            .base_answers
            .pop_front()
            .unwrap_or_else(|| state.land_base.clone());
        Ok(Some(LeasePullRequest {
            number: binding.trim_start_matches('#').parse().unwrap(),
            base_branch,
            merged: state.landed.is_some(),
        }))
    }

    fn pull_request_blockers(
        &self,
        _: &Path,
        number: u64,
    ) -> Result<Option<PullRequestBlockers>, OrbitError> {
        let mut state = self.0.lock().unwrap();
        let Some(pull) = state.land_pull.clone() else {
            return Ok(None);
        };
        if state.landed.is_some() || pull.number != number {
            return Ok(None);
        }
        state.reads += 1;
        assert!(
            state.reads <= LAND_READ_CAP,
            "mergeability reads ran past the landing budget"
        );
        let mut blockers = match state
            .answers
            .pop_front()
            .unwrap_or_else(|| state.repeat.unwrap())
        {
            MergeabilityAnswer::Unknown => {
                return Err(OrbitError::PullRequestMergeabilityUnknown { number });
            }
            MergeabilityAnswer::Conflicting => Self::blockers(pull, true),
            MergeabilityAnswer::Mergeable => {
                let mut blockers = Self::blockers(pull, false);
                if state.no_required_checks {
                    blockers.passed_required_checks.clear();
                }
                blockers
            }
        };
        blockers.head_sha = state
            .head_answers
            .pop_front()
            .or_else(|| state.head.clone())
            .unwrap_or_else(|| LAND_HEAD.into());
        if let Some(passed) = state.passed_check_answers.pop_front() {
            blockers.passed_required_checks = passed;
        }
        blockers.failed_required_checks = state
            .failed_check_answers
            .pop_front()
            .unwrap_or_else(|| state.failed_checks.clone());
        blockers.unreported_required_checks = state.missing_checks.clone();
        blockers.inconclusive_required_checks = state.inconclusive_checks.clone();
        blockers.requires_status_checks = state.requires_status_checks;
        blockers.pending_required_checks = state
            .pending_check_answers
            .pop_front()
            .unwrap_or_else(|| state.pending_checks.clone());
        blockers.merge_base = Some(
            state
                .merge_base_answers
                .pop_front()
                .unwrap_or_else(judged_merge_base),
        );
        Ok(Some(blockers))
    }

    fn merge_pull_request(
        &self,
        _: &Path,
        number: u64,
        head_sha: &str,
        _: &orbit_types::workflow::MergeMessage,
    ) -> Result<PullRequestMergeOutcome, OrbitError> {
        let mut state = self.0.lock().unwrap();
        if let Some(reason) = state.merge_not_sent.clone() {
            return Ok(PullRequestMergeOutcome::NotSent { reason });
        }
        if let Some(error) = state.merge_error.clone() {
            return Err(OrbitError::Execution(error));
        }
        if let Some(reason) = state.merge_refusal.clone() {
            return Ok(PullRequestMergeOutcome::Refused { reason });
        }
        state.merges.push((number, head_sha.into()));
        let pull = state.land_pull.clone().unwrap();
        state.landed = Some(MergedPullRequest {
            pull,
            url: format!("https://github.com/owner/repo/pull/{number}"),
            base_branch: state.land_base.clone(),
            head_sha: head_sha.into(),
            merge_commit: MERGE_COMMIT.into(),
            merged_at: Utc::now(),
        });
        Ok(PullRequestMergeOutcome::Merged {
            merge_commit: MERGE_COMMIT.into(),
        })
    }

    fn pull_request_identity(
        &self,
        _: &Path,
        number: u64,
    ) -> Result<Option<PullRequestIdentity>, OrbitError> {
        Ok(self.0.lock().unwrap().identities.get(&number).cloned())
    }

    fn merged_pull_request_checks(
        &self,
        _: &Path,
        merge: &MergedPullRequest,
    ) -> Result<Option<PullRequestBlockers>, OrbitError> {
        let during = self.0.lock().unwrap().during_checks_read.take();
        if let Some(during) = during {
            during();
        }
        let mut state = self.0.lock().unwrap();
        state.merged_check_reads += 1;
        Ok(state.merged_checks.get(&merge.pull.number).cloned())
    }

    fn merged_pull_requests(&self, _: &Path) -> Result<Vec<MergedPullRequest>, OrbitError> {
        let mut state = self.0.lock().unwrap();
        state.merged_list_reads += 1;
        if state.fails_merged_read() {
            return Err(OrbitError::Execution("forge unavailable".into()));
        }
        let mut merged = state.recent.clone();
        merged.extend(state.landed.clone());
        Ok(merged)
    }

    fn merged_pull_request(
        &self,
        _: &Path,
        number: u64,
    ) -> Result<Option<MergedPullRequest>, OrbitError> {
        let during = self.0.lock().unwrap().during_merged_read.take();
        if let Some(during) = during {
            during();
        }
        let mut state = self.0.lock().unwrap();
        state.merged_single_reads += 1;
        if state.fails_merged_read() {
            return Err(OrbitError::Execution("forge unavailable".into()));
        }
        if state.unmerged.contains_key(&number) {
            return Ok(None);
        }
        Ok(state
            .recent
            .iter()
            .chain(state.older.values())
            .chain(state.landed.iter())
            .find(|m| m.pull.number == number)
            .cloned())
    }

    fn authenticated_login(&self, _: &Path) -> Result<String, OrbitError> {
        Ok(BOT.into())
    }

    fn add_pull_request_label(&self, _: &Path, number: u64, label: &str) -> Result<(), OrbitError> {
        self.label_request(format!("+{number} {label}"))
    }

    fn remove_pull_request_label(
        &self,
        _: &Path,
        number: u64,
        label: &str,
    ) -> Result<(), OrbitError> {
        self.label_request(format!("-{number} {label}"))
    }

    fn close_pull_request(&self, _: &Path, number: u64, comment: &str) -> Result<(), OrbitError> {
        let mut state = self.0.lock().unwrap();
        state.open.remove(&number);
        state.closed.push(number);
        state.closure_comments.insert(number, comment.into());
        Ok(())
    }
}

pub(crate) struct Fixture {
    pub(crate) _root: TempDir,
    pub(crate) runtime: Run,
    pub(crate) forge: FakeForge,
    pub(crate) base: String,
    /// Tags on the next task before its follower claim binds.
    pub(crate) tags_before_claim: std::cell::RefCell<Vec<String>>,
    /// An `unmet_criteria_reported` note recorded on the next claimed task
    /// before its claim binds, as an earlier delivery's report: a bound claim
    /// refuses the owner's history writes.
    pub(crate) report_before_claim: std::cell::RefCell<Option<String>>,
    /// Whether a completion also held the task on that report before the claim
    /// bound, so attention reads it as a current hold while the claim is live.
    pub(crate) hold_report_before_claim: std::cell::Cell<bool>,
    /// The `unmet_criteria` every handoff this fixture builds carries, which
    /// the owner records as the task's report when it accepts the handoff.
    pub(crate) handoff_unmet_criteria: std::cell::RefCell<Option<Vec<UnmetCriterion>>>,
    /// The `owed_criteria` every handoff this fixture builds carries, which
    /// the owner records as owed after deploy when it accepts the handoff.
    pub(crate) handoff_owed_criteria: std::cell::RefCell<Vec<OwedCriterion>>,
    /// An earlier delivery's owed criterion and the operator's `met` or
    /// `failed` result for it, recorded on the next claimed task before its
    /// claim binds: a bound claim refuses both writes.
    pub(crate) measured_before_claim: std::cell::RefCell<Option<(OwedCriterion, &'static str)>>,
    /// What is recorded on the next claimed task before its claim binds.
    pub(crate) update_before_claim: std::cell::RefCell<Option<TaskAutomationUpdate>>,
}

impl Fixture {
    pub(crate) fn new() -> Self {
        Self::with_config("")
    }

    pub(crate) fn insert_claim(runtime: &Run, task_id: &str, run_id: &str, phase: &str) {
        let claim_id = format!("claim-{run_id}");
        let (phase, reservation_time, bound) = match phase {
            "repair_pending" => (phase, -1, true),
            "expired_running" => ("running", -1, true),
            _ => (phase, 1, false),
        };
        let expiry = Utc::now() + chrono::Duration::hours(reservation_time);
        let last_event = if phase == "repair_pending" {
            "landing_repair_pending"
        } else {
            "bound"
        };
        let claim = json!({
            "claim_id": claim_id,
            "task_id": task_id,
            "request_id": format!("req-{run_id}"),
            "executed_on": {"machine_id": "machine-1", "machine_name": null},
            "run_context": {"run_id": run_id, "job_name": "test-job", "machine_name": null},
            "footprint": ["file:shared.txt"],
            "reservation_id": format!("res-{run_id}"),
            "reservation_expires_at": expiry.to_rfc3339(),
            "phase": phase,
        });
        let db = rusqlite::Connection::open(runtime.base().global_root().join("orbit.db")).unwrap();
        let workspace = runtime.base().workspace_id().unwrap();
        let now = Utc::now().to_rfc3339();
        let insert = |kind: &str, payload: Value| {
            db.execute(
                "INSERT INTO task_coordination_rows(workspace_id, kind, row_id, payload_json, journal_id, created_at)
                 VALUES (?1, ?2, ?3, ?4, 'fixture', ?5)",
                rusqlite::params![workspace, kind, claim_id, payload.to_string(), now],
            ).unwrap();
        };
        insert("distributed-execution-claim-v1", claim.clone());
        if bound {
            insert(
                "distributed-claim-lifecycle-v1",
                json!({
                    "claim": claim,
                    "bound_run": {"machine_id": "machine-1", "run_id": run_id},
                    "created_at": now,
                    "updated_at": now,
                    "last_event": last_event,
                    "landing_invalidated": phase == "repair_pending",
                }),
            );
        }
    }

    pub(crate) fn with_config(config: &str) -> Self {
        crate::scenarios::require_isolated_mutable_fixture("task_external_merge::Fixture::new");
        let root =
            TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).expect("create tempdir");
        let global_root = root.path().join("global");
        let repo_root = root.path().join("repo");
        let workspace_root = repo_root.join(".orbit");
        std::fs::create_dir_all(&global_root).expect("create global root");
        std::fs::create_dir_all(&workspace_root).expect("create workspace root");
        std::fs::write(repo_root.join("shared.txt"), "fixture\n").expect("write shared file");
        std::fs::write(workspace_root.join("config.toml"), config).expect("write config");
        let forge = FakeForge::default();
        let runtime = orbit_core::runtime::with_task_pr_forge(
            orbit_core::composition::from_roots(&global_root, &workspace_root)
                .expect("build test runtime"),
            Arc::new(forge.clone()),
        );
        let base = runtime.base().workspace_base_branch().to_string();
        Self {
            _root: root,
            runtime,
            forge,
            base,
            tags_before_claim: std::cell::RefCell::new(Vec::new()),
            report_before_claim: std::cell::RefCell::new(None),
            hold_report_before_claim: std::cell::Cell::new(false),
            handoff_unmet_criteria: std::cell::RefCell::new(Some(Vec::new())),
            handoff_owed_criteria: std::cell::RefCell::new(Vec::new()),
            measured_before_claim: std::cell::RefCell::new(None),
            update_before_claim: std::cell::RefCell::new(None),
        }
    }

    /// A task on `shared.txt` in `status`, with `prs` recorded the way
    /// delivery records them.
    pub(crate) fn add_task(&self, title: &str, status: TaskStatus, prs: &[u64]) -> String {
        task::add_task(
            &self.runtime,
            TaskAddParams {
                title: title.to_string(),
                description: format!("Fixture task: {title}"),
                acceptance_criteria: vec!["Fixture task is observable.".to_string()],
                plan: "Fixture plan.".to_string(),
                context_files: vec!["file:shared.txt".to_string()],
                complexity: TaskComplexity::Low,
                status: Some(status),
                external_refs: prs
                    .iter()
                    .map(|number| ExternalRef::github_pr(number.to_string()).unwrap())
                    .collect(),
                ..Default::default()
            },
        )
        .expect("add task")
        .id
    }

    /// A running execution claim of `task_id` on `shared.txt`.
    pub(crate) fn claim(&self, task_id: &str, run_id: &str) {
        self.claim_with_phase(task_id, run_id, "running");
    }

    /// A live execution claim in `phase` on `shared.txt`.
    pub(crate) fn claim_with_phase(&self, task_id: &str, run_id: &str, phase: &str) {
        Self::insert_claim(&self.runtime, task_id, run_id, phase);
    }

    /// Bind `task_id` to a running run of this process.
    pub(crate) fn bind_live_run(&self, task_id: &str) {
        let jobs = orbit_core::runtime::JobRuns::shared(
            self.runtime.stored().sqlite_store().unwrap(),
            self.runtime.base().workspace_id().unwrap(),
        );
        let run = jobs
            .insert_job_run(
                "task_pr_pipeline",
                1,
                Utc::now(),
                Some(json!({ "task_ids": [task_id] })),
                None,
            )
            .unwrap();
        jobs.mark_job_run_running(&run.run_id, Utc::now(), std::process::id())
            .unwrap();
        orbit_core::test_support::EngineHost::new(&self.runtime)
            .apply_task_automation_update(
                task_id,
                TaskAutomationUpdate {
                    job_run_id: Some(run.run_id),
                    ..TaskAutomationUpdate::default()
                },
            )
            .expect("bind the run");
    }

    pub(crate) fn status(&self, task_id: &str) -> TaskStatus {
        task::get_task(self.runtime.stored(), task_id)
            .unwrap()
            .status
    }

    pub(crate) fn boundary(&self) -> TaskCoordination {
        TaskCoordination::open(
            self.runtime.stored().sqlite_store().unwrap(),
            TaskRegistryStore::open(&task_registry_path(&self.runtime.base().global_root()))
                .unwrap(),
            self.runtime.base().workspace_id().unwrap(),
        )
        .unwrap()
    }

    /// Admit a real claim of a new task for a follower's leaf `leaf-<number>`
    /// under a `pr` contract landing on `landing`, completing as `done` under
    /// the owner's policy or waiting in `review`, and bind the leaf. Returns
    /// the task, its claim and the bound leaf's invocation.
    pub(crate) fn bound_claim(
        &self,
        number: u64,
        landing: &str,
        done: bool,
    ) -> (String, String, ClaimInvocation) {
        self.bound_claim_with_mode(number, landing, done, "pr")
    }

    pub(crate) fn bound_claim_with_mode(
        &self,
        number: u64,
        landing: &str,
        done: bool,
        mode: &str,
    ) -> (String, String, ClaimInvocation) {
        let task = self.add_task("Claimed delivery", TaskStatus::Backlog, &[]);
        let tags = self.tags_before_claim.take();
        if !tags.is_empty() {
            task::update_task_as_human(
                &self.runtime,
                &task,
                task::TaskUpdateParams {
                    tags: Some(tags),
                    ..Default::default()
                },
                "operator".into(),
            )
            .unwrap();
        }
        if let Some(note) = self.report_before_claim.borrow_mut().take() {
            self.report_unmet_criteria(&task, &note);
        }
        if self.hold_report_before_claim.take() {
            self.hold_unmet_criteria(&task);
        }
        if let Some((owed, outcome)) = self.measured_before_claim.borrow_mut().take() {
            self.record_earlier_measurement(&task, owed, outcome);
        }
        if let Some(update) = self.update_before_claim.take() {
            orbit_core::test_support::EngineHost::new(&self.runtime)
                .apply_task_automation_update(&task, update)
                .expect("record the earlier update");
        }
        let boundary = self.boundary();
        let ship = AdmissionShipContract {
            mode: mode.into(),
            base_branch: self.base.clone(),
            landing_branch: landing.into(),
            before_pr: false,
            before_landing: false,
            completion: if done { "done" } else { "review" }.into(),
            authorization_reference: done.then(|| COMPLETION_POLICY.to_string()),
            review: None,
        };
        let run_context = AdmissionRunContext {
            run_id: format!("drain-{number}"),
            job_name: "workspace_pull_pipeline".into(),
            machine_name: None,
        };
        let mut request = crate::admission_test_support::admission_request(
            format!("req-{number}"),
            run_context,
            ship.clone(),
        );
        request.caller_version = "test".into();
        request.review_gate = true;
        let repo = self._root.path().join("repo");
        let location = ExecutionLocation {
            machine_id: FOLLOWER_ID.into(),
            machine_name: Some("follower".into()),
        };
        let identity = if mode == "local" {
            AdmissionIdentity::trusted_local(location)
        } else {
            AdmissionIdentity::trusted_remote(location)
        };
        let AdmissionLookup::Found { receipt, .. } = boundary
            .admit_task(AdmissionCall {
                identity: &identity,
                request: &request,
                ordering: &AdmissionOrdering::default(),
                owner_version: "test",
                repo_root: &repo,
                orbit_dir: &repo.join(".orbit"),
                admission_holds: &BTreeMap::new(),
                held: &BTreeMap::new(),
                validation_hold: &|_, _, _| Ok(None),
                effective_task: None,
                guidance_capture: None,
            })
            .unwrap()
        else {
            panic!("admission receipt missing");
        };
        let claim = receipt
            .claim
            .clone()
            .unwrap_or_else(|| panic!("task not admitted: {receipt:?}"));
        assert_eq!(claim.task_id, task);
        let run = ClaimRun {
            machine_id: FOLLOWER_ID.into(),
            run_id: format!("leaf-{number}"),
        };
        let worker = ClaimInvocation::trusted_worker(
            task.clone(),
            claim.claim_id.clone(),
            FOLLOWER_ID.into(),
            None,
        );
        task::mutate_execution_claim(
            self.runtime.host(),
            Some(&worker),
            "bind",
            &ClaimMutation::Bind {
                run: run.clone(),
                ship,
            },
        )
        .unwrap();
        let worker = ClaimInvocation::trusted_worker(
            task.clone(),
            claim.claim_id.clone(),
            FOLLOWER_ID.into(),
            Some(run),
        );
        (task, claim.claim_id, worker)
    }

    /// Admit and bind a real claim, then release its held PR or fail with a
    /// kept candidate. Neither path accepts a handoff or adds a task PR ref.
    pub(crate) fn released_pr(&self, number: u64, held: bool, landing: &str) -> String {
        let (task, claim_id, worker) = self.bound_claim(number, landing, false);
        let head = format!("orbit/{task}-claimed");
        let mut evidence = ClaimEvidence {
            summary: Some("Leaf stopped after opening its PR".into()),
            ..Default::default()
        };
        if held {
            evidence.evidence_hold = Some(
                serde_json::from_value(json!({
                    "schema_version": 1, "attempt_id": "review", "lineage_key": "lineage",
                    "run_id": format!("leaf-{number}"),
                    "candidate": {"commit": MERGE_COMMIT, "tree": MERGE_COMMIT},
                    "task_meaning_digest": "fixture", "requirements": [],
                    "published_ref": format!("refs/heads/orbit-evidence/{task}")
                }))
                .unwrap(),
            );
            evidence.held_pull_request = Some(
                serde_json::from_value(json!({
                    "number": number.to_string(), "head": head
                }))
                .unwrap(),
            );
        } else {
            evidence.failure = Some(
                serde_json::from_value(json!({
                    "class": "candidate", "reason": "Leaf failed after opening its PR",
                    "candidate": {
                        "branch": head, "head_sha": MERGE_COMMIT,
                        "pull_request": number.to_string(), "published": true
                    }
                }))
                .unwrap(),
            );
        }
        let mutation = if held {
            ClaimMutation::Release(evidence)
        } else {
            ClaimMutation::Fail(evidence)
        };
        task::mutate_execution_claim(self.runtime.host(), Some(&worker), "release", &mutation)
            .unwrap();
        assert!(
            task::get_task(self.runtime.stored(), &task)
                .unwrap()
                .external_refs
                .is_empty()
        );
        assert!(
            self.boundary()
                .find_accepted_handoff(&claim_id)
                .unwrap()
                .is_none()
        );
        task
    }

    pub(crate) fn handoff_obj(
        &self,
        task: &str,
        claim_id: &str,
        number: u64,
        revisions: (SourceRevision, SourceRevision),
        delivery: HandoffDelivery,
        summary: &str,
    ) -> TaskHandoff {
        TaskHandoff {
            schema_version: 1,
            workspace_id: self.runtime.base().workspace_id().unwrap(),
            task_id: task.into(),
            claim_id: claim_id.into(),
            machine_id: FOLLOWER_ID.into(),
            run_id: format!("leaf-{number}"),
            candidate: HandoffCandidate {
                repository: "owner/repository".into(),
                source_branch: format!("orbit/{task}-47642870"),
                base_branch: self.base.clone(),
                landing_branch: LANDING.into(),
                candidate: revisions.0,
                base: revisions.1,
                delivery,
            },
            review: HandoffReview {
                selective_receipt: None,
                policy: ReviewTiming::None,
                disposition: HandoffReviewDisposition::NotRequired,
            },
            execution_summary: summary.into(),
            validation: vec![],
            footprint_widening: vec![],
            owed_criteria: self.handoff_owed_criteria.borrow().clone(),
            unmet_criteria: self.handoff_unmet_criteria.borrow().clone(),
            regression_from: vec![],
            visual: None,
        }
    }

    pub(crate) fn handed_off(&self, number: u64, authority: Authority) -> Handoff {
        self.handed_off_with_delivery(number, authority, HandoffDelivery::PullRequest { number })
    }

    /// A follower's leaf hands off `delivery`, then follows `authority`.
    pub(crate) fn handed_off_with_delivery(
        &self,
        number: u64,
        authority: Authority,
        delivery: HandoffDelivery,
    ) -> Handoff {
        self.handed_off_with_stop_hold(number, authority, delivery, None)
    }

    /// Optionally record a standing completion hold before the landing stops.
    pub(crate) fn handed_off_with_stop_hold(
        &self,
        number: u64,
        authority: Authority,
        delivery: HandoffDelivery,
        completion_hold: Option<CompletionHold>,
    ) -> Handoff {
        assert!(completion_hold.is_none() || authority.stopped());
        let authorized = !matches!(
            authority,
            Authority::Unapproved | Authority::ApprovedStopped
        );
        let mode = if matches!(&delivery, HandoffDelivery::LocalCandidate) {
            "local"
        } else {
            "pr"
        };
        let (task, claim_id, worker) =
            self.bound_claim_with_mode(number, LANDING, authorized, mode);
        let (candidate_revision, base_revision) = if authority.stopped()
            || authority == Authority::Dispatched
            || authority == Authority::Revoked
                && matches!(delivery, HandoffDelivery::PullRequest { .. })
        {
            let repo = self.runtime.base().paths().repo_root.clone();
            settlement_git(&repo, &["init", "-q", "-b", &self.base]);
            settlement_git(&repo, &["add", "shared.txt"]);
            settlement_git(&repo, &["commit", "-qm", "base"]);
            let base = settlement_revision(&repo, "HEAD");
            if self.base != LANDING {
                settlement_git(&repo, &["branch", LANDING]);
            }
            settlement_git(
                &repo,
                &["checkout", "-qb", &format!("orbit/{task}-47642870")],
            );
            std::fs::write(repo.join("delivery.txt"), "candidate\n").unwrap();
            settlement_git(&repo, &["add", "delivery.txt"]);
            settlement_git(&repo, &["commit", "-qm", "candidate"]);
            let candidate = settlement_revision(&repo, "HEAD");
            settlement_git(&repo, &["checkout", "-q", &self.base]);
            (candidate, base)
        } else {
            (rev("a", "b"), rev("c", "d"))
        };
        let handoff = self.handoff_obj(
            &task,
            &claim_id,
            number,
            (candidate_revision, base_revision),
            delivery,
            "Outcome: success",
        );
        let observation = HandoffObservation {
            footprint_widening: vec![],
            candidate: handoff.candidate.clone(),
            required_commands: vec![],
            owner_completion_authority: authorized.then(|| COMPLETION_POLICY.to_string()),
            review: None,
            known_red: vec![],
            light_delivery: vec![],
        };
        task::mutate_execution_claim(
            self.runtime.host(),
            Some(&worker.with_handoff_observation(observation.clone())),
            "handoff",
            &ClaimMutation::AcceptHandoff(handoff),
        )
        .expect("the owner accepts the handoff");
        assert_eq!(self.status(&task), TaskStatus::Review);
        let handoff_id =
            orbit_core::app::review::accepted_task_handoff(self.runtime.stored(), &claim_id)
                .unwrap()
                .handoff_id;

        let operator =
            ClaimInvocation::trusted_operator(task.clone(), claim_id.clone(), "operator".into());
        let landing = |mutation_id: &str, mutation: ClaimMutation| {
            task::mutate_execution_claim(
                self.runtime.host(),
                Some(&operator),
                mutation_id,
                &mutation,
            )
            .unwrap_or_else(|error| panic!("{mutation_id}: {error}"));
        };
        if authority == Authority::ApprovedStopped {
            task::mutate_execution_claim(
                self.runtime.host(),
                Some(
                    &operator
                        .clone()
                        .with_handoff_observation(observation.clone()),
                ),
                "approve",
                &ClaimMutation::ApproveHandoff {
                    handoff_id: handoff_id.clone(),
                    candidate: observation.candidate.clone(),
                },
            )
            .expect("the operator approves the handoff");
        }
        if matches!(
            authority,
            Authority::Revoked | Authority::RevokedWhileDispatched | Authority::Dispatched
        ) || authority.stopped()
        {
            landing(
                "dispatch",
                ClaimMutation::DispatchLanding {
                    handoff_id: handoff_id.clone(),
                    job_run_id: completion_hold.as_ref().map(|hold| hold.run_id.clone()),
                },
            );
        }
        if authority == Authority::Revoked || authority.stopped() {
            let reason = if let Some(hold) = completion_hold {
                let reason = hold.summary();
                let history = TaskHistoryEntry::new(Utc::now(), "system", COMPLETION_HELD_EVENT)
                    .with_note(Some(reason.clone()))
                    .with_decision(Some(TaskDecision::CompletionHeld(hold)));
                orbit_core::test_support::EngineHost::new(&self.runtime)
                    .record_handoff_landing_completion_hold(&handoff_id, &history, &reason)
                    .expect("record the standing completion hold");
                reason
            } else {
                json!({
                    "schema_version": 1,
                    "kind": "owner_landing_refusal",
                    "reason": {"value": "the pull request's required checks are not green"},
                    "observation": {"classification": {"value": "blocked"}},
                })
                .to_string()
            };
            landing(
                "stop",
                ClaimMutation::StopLanding {
                    handoff_id: handoff_id.clone(),
                    reason,
                    disposition: orbit_store::contract::LandingStopDisposition::Hold,
                },
            );
        }
        if matches!(
            authority,
            Authority::Revoked | Authority::RevokedWhileDispatched
        ) {
            orbit_core::app::review::revoke_handoff_as_operator(
                self.runtime.host(),
                &handoff_id,
                &ExpectedCandidate {
                    candidate_commit: observation.candidate.candidate.commit.clone(),
                    base_commit: observation.candidate.base.commit.clone(),
                },
                "operator",
                "the release PR will be merged by hand",
                "operator-revoke",
                "revoke",
            )
            .expect("the operator revokes completion authority");
        }
        Handoff {
            task,
            claim_id,
            handoff_id,
        }
    }

    /// The phase of `claim_id` on the owner.
    pub(crate) fn claim_phase(&self, claim_id: &str) -> ExecutionClaimPhase {
        task::inspect_execution_claims(self.runtime.stored())
            .unwrap()
            .into_iter()
            .find(|state| state.claim.claim_id == claim_id)
            .unwrap_or_else(|| panic!("no claim {claim_id}"))
            .claim
            .phase
    }

    // -- shared scenario helpers --
    pub(crate) fn merge(&self, n: u64, task: &str, author: &str, base: &str) {
        self.forge.merge_recent(n, task, author, base);
        let claims =
            task::inspect_task_execution_claims(self.runtime.stored(), task).unwrap_or_default();
        if let Some(candidate) = claims
            .into_iter()
            .filter_map(|claim| {
                orbit_core::app::review::accepted_task_handoff(
                    self.runtime.stored(),
                    &claim.claim.claim_id,
                )
                .ok()
            })
            .map(|accepted| accepted.handoff.candidate)
            .find(|candidate| candidate.delivery == (HandoffDelivery::PullRequest { number: n }))
        {
            self.forge.0.lock().unwrap().recent.last_mut().unwrap().url =
                format!("https://github.com/{}/pull/{n}", candidate.repository);
        }
    }

    pub(crate) fn push_merged(&self, n: u64, head: String, body: String, author: &str, base: &str) {
        self.forge
            .0
            .lock()
            .unwrap()
            .recent
            .push(FakeForge::merged(n, head, body, author, base));
    }

    pub(crate) fn mark_unmerged(&self, n: u64, kind: &'static str) {
        self.forge.0.lock().unwrap().unmerged.insert(n, kind);
    }

    pub(crate) fn set_forge_down(&self, down: bool) {
        self.forge.0.lock().unwrap().fail_merged = down;
    }

    /// The implement step's `unmet_criteria_reported` entry on `task`, written
    /// by automation with `note` as its body.
    pub(crate) fn report_unmet_criteria(&self, task: &str, note: &str) {
        orbit_core::test_support::EngineHost::new(&self.runtime)
            .apply_task_automation_update(
                task,
                TaskAutomationUpdate {
                    append_history: vec![
                        orbit_types::task::TaskHistoryEntry::new(
                            Utc::now(),
                            "system",
                            orbit_types::workflow::UNMET_CRITERIA_REPORTED_EVENT,
                        )
                        .with_note(Some(note.to_string())),
                    ],
                    ..TaskAutomationUpdate::default()
                },
            )
            .unwrap();
    }

    /// The hold a completion records on the task's current report.
    pub(crate) fn hold_unmet_criteria(&self, task: &str) {
        orbit_core::test_support::EngineHost::new(&self.runtime)
            .apply_task_automation_update(
                task,
                TaskAutomationUpdate {
                    append_history: vec![
                        orbit_types::task::TaskHistoryEntry::new(
                            Utc::now(),
                            "system",
                            orbit_types::workflow::UNMET_CRITERIA_HELD_EVENT,
                        )
                        .with_note(Some("held for review: criterion 2 partial".into())),
                    ],
                    ..TaskAutomationUpdate::default()
                },
            )
            .unwrap();
    }

    /// A report naming criterion 2 as `partial`, as an implementer hands off.
    pub(crate) fn report_partial_criterion(&self, task: &str) {
        self.report_unmet_criteria(task, &partial_criterion_report().to_string());
    }

    /// A later handoff reporting every criterion met.
    pub(crate) fn clear_unmet_criteria(&self, task: &str) {
        self.report_unmet_criteria(
            task,
            &json!({"run_id": "jrun-later", "criteria": []}).to_string(),
        );
    }

    pub(crate) fn settle_one(&self, task: &str) -> ExternalMergeSettlement {
        task::settle_externally_merged_task(&self.runtime, task).expect("task settles")
    }

    pub(crate) fn settle_err(&self, task: &str, case: &str) -> String {
        task::settle_externally_merged_task(&self.runtime, task)
            .expect_err(case)
            .to_string()
    }

    pub(crate) fn settle_all(&self) -> Vec<ExternalMergeSettlement> {
        task::settle_externally_merged_tasks(&self.runtime).expect("owner pass")
    }

    pub(crate) fn assert_status(&self, task: &str, want: TaskStatus, case: &str) {
        assert_eq!(self.status(task), want, "{case}");
    }

    pub(crate) fn assert_phase(&self, claim: &str, want: ExecutionClaimPhase, case: &str) {
        assert_eq!(self.claim_phase(claim), want, "{case}");
    }

    pub(crate) fn assert_done(&self, task: &str, case: &str) {
        self.assert_status(task, TaskStatus::Done, case);
    }

    pub(crate) fn note_has(&self, task: &str, parts: &[&str], case: &str) {
        let note = self.settled_note(task);
        for part in parts {
            assert!(note.contains(part), "{case}: missing {part}: {note}");
        }
    }

    pub(crate) fn history_to(&self, task: &str, to: TaskStatus, case: &str) {
        assert_eq!(self.settled_entry(task).to_status, Some(to), "{case}");
    }

    pub(crate) fn history_is(&self, task: &str, from: TaskStatus, to: TaskStatus, case: &str) {
        let entry = self.settled_entry(task);
        assert_eq!(
            (entry.from_status, entry.to_status),
            (Some(from), Some(to)),
            "{case}"
        );
    }

    pub(crate) fn settled_entry(&self, task: &str) -> orbit_types::task::TaskHistoryEntry {
        task::get_task_history(self.runtime.stored(), task)
            .unwrap()
            .into_iter()
            .find(|e| e.event == EXTERNAL_MERGE_SETTLED_EVENT)
            .expect("settlement recorded in history")
    }

    pub(crate) fn settled_note(&self, task: &str) -> String {
        self.settled_entry(task).note.unwrap_or_default()
    }

    pub(crate) fn assert_no_settled(&self, task: &str, case: &str) {
        assert!(
            !task::get_task_history(self.runtime.stored(), task)
                .unwrap()
                .iter()
                .any(|e| e.event == EXTERNAL_MERGE_SETTLED_EVENT),
            "{case}"
        );
    }

    pub(crate) fn older_merge(&self, n: u64, task: &str) {
        let base = self.base.clone();
        self.forge.0.lock().unwrap().older.insert(
            n,
            FakeForge::merged(
                n,
                format!("orbit/{task}-aaaa1111"),
                format!("Delivers {task}."),
                BOT,
                &base,
            ),
        );
    }

    /// The owner console's completion authority for `task`'s handoff.
    pub(crate) fn console_authority(&self, task: &str) -> serde_json::Value {
        let console = orbit_core::app::review::distributed_claim_console_filtered(
            &self.runtime,
            Some(task),
            DistributedClaimState::All,
            true,
        )
        .unwrap();
        console["claims"][0]["handoff"]["authority"].clone()
    }

    /// An earlier delivery's `post_deploy_owed` entry on `task`, then the
    /// operator's `outcome` for it.
    fn record_earlier_measurement(&self, task: &str, owed: OwedCriterion, outcome: &str) {
        let criterion = owed.criterion;
        let record = PostDeployOwed {
            run_id: "jrun-earlier".into(),
            criteria: vec![owed],
        };
        let entry = TaskHistoryEntry::new(Utc::now(), "system", POST_DEPLOY_OWED_EVENT)
            .with_note(Some(serde_json::to_string(&record).unwrap()))
            .with_decision(Some(TaskDecision::PostDeployOwed(record)));
        orbit_core::test_support::EngineHost::new(&self.runtime)
            .apply_task_automation_update(
                task,
                TaskAutomationUpdate {
                    append_history: vec![entry],
                    ..Default::default()
                },
            )
            .expect("record the earlier owed criterion");
        task::update_task_as_human(
            &self.runtime,
            task,
            task::TaskUpdateParams {
                comment: Some(format!(
                    "post-deploy: {outcome} {criterion}\nmeasured on the deployed build"
                )),
                ..Default::default()
            },
            "human:fixture".into(),
        )
        .expect("record the earlier measurement");
    }
}

pub(crate) struct TickProvider {
    pub(crate) runtime: Run,
    pub(crate) replica: bool,
}

impl RoutineWorkspaceProvider for TickProvider {
    fn discover_workspaces(&self, _: &Path) -> Result<DiscoveredWorkspaces, OrbitError> {
        let workspace = Workspace {
            id: self.runtime.base().workspace_id()?,
            name: "tick-workspace".into(),
            retired_names: Vec::new(),
            owner_machine_id: None,
            git_remote: None,
            ship_mode: None,
            base_branch: "main".into(),
            status: WorkspaceStatus::Active,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };
        let pair = (workspace, self.runtime.clone());
        if self.replica {
            Ok(DiscoveredWorkspaces {
                replicas: vec![pair],
                ..DiscoveredWorkspaces::default()
            })
        } else {
            Ok(DiscoveredWorkspaces {
                entries: vec![pair],
                ..DiscoveredWorkspaces::default()
            })
        }
    }
}

pub(crate) fn tick(fx: &Fixture, dry_run: bool, replica: bool) -> SweepOutcome {
    tick_at(fx, dry_run, replica, Utc::now())
}

/// [`tick`] with the pass's clock at `now`.
pub(crate) fn tick_at(
    fx: &Fixture,
    dry_run: bool,
    replica: bool,
    now: chrono::DateTime<Utc>,
) -> SweepOutcome {
    orbit_core::test_support::run_sweep_at(
        &fx.runtime.base().global_root(),
        SweepOptions {
            dry_run,
            ..SweepOptions::default()
        },
        RoutineMachineIdentity {
            machine_id: "tick-machine".into(),
            machine_name: "tick-host".into(),
        },
        &TickProvider {
            runtime: fx.runtime.clone(),
            replica,
        },
        now,
    )
    .expect("the tick runs")
}

pub(crate) fn rev(commit: &str, tree: &str) -> SourceRevision {
    SourceRevision {
        commit: commit.repeat(40),
        tree: tree.repeat(40),
    }
}

pub(crate) fn settlement_git(repo: &Path, args: &[&str]) -> String {
    let output = crate::git_test_support::command()
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
        ])
        .args(args)
        .current_dir(repo)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_string()
}

pub(crate) fn settlement_revision(repo: &Path, reference: &str) -> SourceRevision {
    SourceRevision {
        commit: settlement_git(repo, &["rev-parse", reference]),
        tree: settlement_git(repo, &["rev-parse", &format!("{reference}^{{tree}}")]),
    }
}

pub(crate) fn tree_of(repo: &Path, rev: &str) -> String {
    settlement_git(repo, &["rev-parse", &format!("{rev}^{{tree}}")])
}

pub(crate) fn commit_tree(repo: &Path, tree: &str, parents: &[&str], msg: &str) -> String {
    let mut args = vec!["commit-tree", tree];
    for parent in parents {
        args.extend(["-p", parent]);
    }
    args.extend(["-m", msg]);
    settlement_git(repo, &args)
}

pub(crate) fn update_ref(repo: &Path, name: &str, value: &str) {
    settlement_git(repo, &["update-ref", name, value]);
}

/// Land a commit naming `task` on the runtime's base branch as last fetched,
/// the evidence an ordinary close from review looks for.
pub(crate) fn land_commit_naming(runtime: &Run, task: &str) {
    let repo = &runtime.base().paths().repo_root;
    let base = runtime.base().workspace_base_branch();
    let base = base.strip_prefix("origin/").unwrap_or(base);
    let parent = [
        format!("refs/remotes/origin/{base}"),
        format!("refs/heads/{base}"),
    ]
    .into_iter()
    .find(|name| {
        let args = ["for-each-ref", name];
        !settlement_git(repo, &args).is_empty()
    });
    let tree = match &parent {
        Some(parent) => tree_of(repo, parent),
        None => settlement_git(repo, &["hash-object", "-w", "-t", "tree", "/dev/null"]),
    };
    let parents = parent
        .iter()
        .map(|name| settlement_git(repo, &["rev-parse", name]))
        .collect::<Vec<_>>();
    let parents = parents.iter().map(String::as_str).collect::<Vec<_>>();
    let commit = commit_tree(repo, &tree, &parents, &format!("fix: deliver [{task}]"));
    update_ref(repo, &format!("refs/remotes/origin/{base}"), &commit);
}

pub(crate) fn mergeability_land(
    answers: &[MergeabilityAnswer],
    repeat: MergeabilityAnswer,
) -> (Fixture, FakeForge, String) {
    let fx = Fixture::new();
    let task = fx.add_task("Mergeability land", TaskStatus::Review, &[LAND_PR]);
    fx.forge
        .script_land(&task, &fx.base.clone(), answers, repeat);
    let forge = fx.forge.clone();
    (fx, forge, task)
}

pub(crate) fn virtual_mergeability_wait() -> orbit_common::test_env::ScopedEnv {
    orbit_common::test_env::scoped([("ORBIT_TEST_MERGEABILITY_WAIT", Some("virtual"))])
}

/// An implementer's report naming criterion 2 as `partial`.
pub(crate) fn partial_criterion_report() -> serde_json::Value {
    json!({"run_id": "jrun-held", "criteria": [
        {"criterion": 2, "status": "partial", "reason": "docs missing"}
    ]})
}

/// The `unmet_criteria` of [`partial_criterion_report`], as a handoff carries it.
pub(crate) fn partial_criterion() -> Vec<UnmetCriterion> {
    serde_json::from_value(partial_criterion_report()["criteria"].clone()).expect("unmet criteria")
}

/// The base a fake forge reports for every blockers read: the same answer on
/// the verdict's read and on the reread before the merge, so the merge goes.
pub(crate) fn judged_merge_base() -> ForgeMergeBase {
    ForgeMergeBase {
        base_branch: "main".into(),
        base_sha: "base-tip".into(),
        required_gates: Vec::new(),
    }
}
