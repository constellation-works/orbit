use orbit_common::{OrbitError, PrivateVcsFailureClass};
use orbit_types::workflow::{DeliveryRefusal, RequiredGate};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::Path;

use super::check_category::ObservedCheckPolicy;
use super::configured_gate::describe_failure;
use crate::executor::automation::vcs::delivery::workflow_failure;
use crate::executor::automation::vcs::operations;
use crate::executor::automation::vcs::pr::ReadView;
use crate::executor::automation::vcs::pr::answer::{
    CheckState, PullRequestStatus, RequiredChecks, StatusCheck,
};
use crate::executor::automation::vcs::pr::current_gate::{
    CurrentGatesError, PolicyGates, read_current_gates,
};
use crate::executor::automation::vcs::pr::merge_state::{
    BlockedCheckRefusal, PrMergeBlock, blocked_checks, has_failed_pr_check,
};
use crate::executor::automation::vcs::pr::{
    PendingCheckTarget, PrMergeState, classify_pr_state, diagnostics,
};
use crate::executor::automation::vcs::review::{OwedHostedChecks, Requirements};

/// Polls a `BLOCKED` head with no failed and no running check is waited on
/// before it counts as blocked: a freshly published head can report no
/// checks until the provider queues them.
pub(in crate::executor::automation::vcs::delivery) const UNSETTLED_BLOCKED_POLLS: u32 = 4;

/// Which consumer may refine a failed rollup into a bounded required-check wait.
#[derive(Clone, Copy)]
pub(in crate::executor::automation::vcs) enum BlockedCheckWait<'a> {
    /// Owner landing classifies failed checks against branch policy and
    /// captured review-owed checks so optional failures do not abort a
    /// required wait or trigger recovery.
    Owner(&'a [String]),
    /// Completion without auto-fix shares the bounded policy graces, but a
    /// running check current policy does not require never waits: the head
    /// stays BLOCKED and stops as requirements unsatisfied.
    Completion,
    /// Auto-fix classifies failures against policy before deciding to recover.
    AutoFix,
}

/// [ORB-16339] Why the last observation of a BLOCKED head waited although the
/// head reported nothing pending and nothing failed.
enum UnreportedWait {
    None,
    /// Current branch policy names these checks, and the head has not
    /// reported them yet.
    Missing(Vec<String>),
    /// Current branch policy names these checks, and the head has reported
    /// them still running (never failed).
    Pending(Vec<String>),
    /// Branch policy could not be read, so a bounded grace stands in for it.
    Unsettled(String),
    /// Branch policy names nothing missing or pending, but the rollup still
    /// reports checks running. Owner landing waits within its deadline.
    RollupPending(Vec<String>),
    /// Branch policy names nothing missing or pending, but the provider
    /// still reports BLOCKED: its merge state may lag the checks that just
    /// passed, so a bounded grace re-polls it.
    LaggingMergeState,
    /// [ORB-34907] The provider reports the head mergeable, but a hosted
    /// check the review owed it has not reported an explicit success.
    OwedHosted(Vec<String>),
    /// The base requires no status checks, so every check the head reported
    /// is required for this landing. These are still running.
    ChecksWithoutBranchRule {
        names: Vec<String>,
        base: String,
    },
    /// The status read reported these checks and the newer head-bound read
    /// omitted them, so neither read was judged.
    InconsistentEvidence(Vec<String>),
}

/// Required checks a freshly published head has not reported yet, tracked
/// across one completion or landing wait. A head can read BLOCKED for a few
/// seconds before the provider queues its first check run.
pub(in crate::executor::automation::vcs) struct UnreportedChecks {
    last: UnreportedWait,
    /// Latest required-check observation; diagnostic only, never authority.
    pub(in crate::executor::automation::vcs) required_observation: Value,
    policy_observation: Value,
    /// Observations waited on while branch policy was unreadable.
    unsettled_polls: u32,
    /// Observations waited on while the provider merge state lagged
    /// behind checks that had already passed.
    lagging_blocked_polls: u32,
    /// [ORB-23812] The last observation found no run, queued or otherwise,
    /// of any check current branch policy requires on the head.
    no_required_check_run: bool,
    /// [ORB-24457] The forge adapter reported a workflow run for this head,
    /// in any state. A missing answer is false, so a scripted host that omits
    /// the field keeps the dropped-event path.
    head_workflow_present: bool,
    /// Adapter-verified workflow failures whose protected checks never ran.
    pub(in crate::executor::automation::vcs::delivery) failed_workflow_runs:
        Vec<orbit_types::workflow::PrInfrastructureEvidence>,
    /// Last head-verified required-check answer, reused only to answer
    /// "a required check is still pending" on a later BLOCKED poll of the
    /// same head. Never consulted on a Mergeable head, so the fresh
    /// failed-history guard before a merge request is unaffected.
    cached_required_checks: Option<RequiredChecks>,
    /// Observation captured with `cached_required_checks`; diagnostic
    /// only, restored (marked reused) when the cache answers a poll.
    cached_required_observation: Value,
    /// The mergeable-head policy gate refused. Owner landing must not rerun
    /// or refresh the base out of that refusal.
    configured_policy_refusal: bool,
    /// The base and its required-check policy as the latest mergeable
    /// verdict read them. A merge confirms both are unchanged first.
    merge_base: Option<super::base_guard::MergeBaseEvidence>,
    /// The latest Pending verdict is a required check the forge itself
    /// holds a BLOCKED head on. Any other Pending is held only locally, so
    /// the forge would merge it without waiting.
    forge_holds_pending: bool,
    /// Policy classification established by the latest `checked_pr_state`
    /// observation, separating required, review-owed and optional checks.
    observed_policy: ObservedCheckPolicy,
    /// `observed_policy` comes from an earlier poll's required-check answer,
    /// so the current `pr.status` is the newer read.
    required_read_reused: bool,
}

impl UnreportedChecks {
    pub(in crate::executor::automation::vcs) fn new() -> Self {
        Self {
            last: UnreportedWait::None,
            required_observation: json!({"state":"not_collected"}),
            policy_observation: json!({"state":"not_collected"}),
            unsettled_polls: 0,
            lagging_blocked_polls: 0,
            no_required_check_run: false,
            head_workflow_present: false,
            failed_workflow_runs: Vec::new(),
            cached_required_checks: None,
            cached_required_observation: json!({"state":"not_collected"}),
            configured_policy_refusal: false,
            merge_base: None,
            forge_holds_pending: false,
            observed_policy: ObservedCheckPolicy::NotCollected,
            required_read_reused: false,
        }
    }

    /// Whether the forge itself holds the head on the pending required
    /// checks, so its auto-merge would wait for them too.
    pub(in crate::executor::automation::vcs) fn forge_holds_pending(&self) -> bool {
        self.forge_holds_pending
    }

    /// The base and policy the latest mergeable verdict was judged against.
    pub(in crate::executor::automation::vcs) fn merge_base(
        &self,
    ) -> Option<&super::base_guard::MergeBaseEvidence> {
        self.merge_base.as_ref()
    }

    /// Whether the mergeable-head policy gate refused.
    pub(in crate::executor::automation::vcs) fn refuses_configured_policy(&self) -> bool {
        self.configured_policy_refusal
    }

    /// [ORB-23812] Whether the last observation of a BLOCKED head found
    /// readable branch policy requiring checks, and no report at all (not
    /// even queued or pending) of any of them. A head whose required checks
    /// are pending, queued, failed or reported skipped is never this state.
    pub(in crate::executor::automation::vcs) fn no_required_check_run(&self) -> bool {
        self.no_required_check_run
    }

    /// [ORB-24457] Whether the last current-gates answer reported a workflow
    /// run for this head. Any state counts: a queued run has no check runs
    /// yet, and that is checks still pending, not a dropped event.
    pub(in crate::executor::automation::vcs) fn head_workflow_present(&self) -> bool {
        self.head_workflow_present
    }

    /// Whether the last observation waits for checks readable policy names.
    /// Absent-context recovery may still diagnose such a head.
    pub(in crate::executor::automation::vcs) fn awaiting_policy_checks(&self) -> bool {
        matches!(self.last, UnreportedWait::Missing(_))
    }

    /// The head SHA and required/owed check-run names a pending-wait loop can
    /// re-poll with one `ci.commit_check_runs` read instead of full PR status
    /// and jobs listings. Returns `None` unless the current rollup shows at
    /// least one required (or owed) `CheckRun` still pending on the same head
    /// and no required check has failed.
    pub(in crate::executor::automation::vcs) fn pending_check_target(
        &self,
        status: &PullRequestStatus,
        owed: &[String],
    ) -> Option<PendingCheckTarget> {
        let head_sha = status.head_sha.as_deref()?;
        let checks = status.status_checks.as_deref()?;
        if let Some(cached) = self.cached_required_checks.as_ref().filter(|cached| {
            cached.head_sha == head_sha
                && cached.reported_head_sha.as_deref() == Some(head_sha)
                && !cached.checks.is_empty()
        }) {
            if cached
                .checks
                .iter()
                .any(|check| check.state == Some(CheckState::Failed))
                || checks.iter().any(|check| {
                    (check.state == Some(CheckState::Failed)
                        || check.owed_state == Some(CheckState::Failed))
                        && owed.iter().any(|name| check.matches_name(name))
                })
            {
                return None;
            }
            let required_names: Vec<String> = cached
                .checks
                .iter()
                .filter(|check| check.is_check_run)
                .filter_map(|check| check.name.clone())
                .collect();
            let pending_required_check_run = checks.iter().any(|check| {
                check.is_check_run
                    && check.state == Some(CheckState::Pending)
                    && check
                        .name
                        .as_deref()
                        .is_some_and(|name| cached.requires(check.workflow_name.as_deref(), name))
            });
            let pending_owed_check_run = checks.iter().any(|check| {
                check.is_check_run
                    && check.owed_state == Some(CheckState::Pending)
                    && owed.iter().any(|name| check.matches_name(name))
            });
            if (!required_names.is_empty() && pending_required_check_run) || pending_owed_check_run
            {
                return Some(PendingCheckTarget {
                    head_sha: head_sha.to_string(),
                    required_names,
                    owed_names: owed.to_vec(),
                    owed_bare_names: owed_check_run_aliases(checks, owed),
                    names_are_pending_snapshot: false,
                });
            }
            return None;
        }
        if status
            .merge_state_status
            .as_deref()
            .is_some_and(|merge_state| merge_state.eq_ignore_ascii_case("PENDING"))
        {
            if checks
                .iter()
                .any(|check| check.state == Some(CheckState::Failed))
            {
                return None;
            }
            let pending_check_runs: Vec<String> = checks
                .iter()
                .filter(|check| check.is_check_run && check.state == Some(CheckState::Pending))
                .filter_map(|check| check.name.clone())
                .collect();
            if !pending_check_runs.is_empty() {
                return Some(PendingCheckTarget {
                    head_sha: head_sha.to_string(),
                    required_names: pending_check_runs,
                    owed_names: owed.to_vec(),
                    owed_bare_names: owed_check_run_aliases(checks, owed),
                    names_are_pending_snapshot: true,
                });
            }
        }
        None
    }

    /// Base tip from the last required-checks read, when that read reported one.
    /// A cheap check-runs poll does not fetch a new tip.
    pub(in crate::executor::automation::vcs) fn observed_base_tip(&self) -> Option<&str> {
        self.cached_required_checks
            .as_ref()
            .and_then(|checks| checks.base_sha.as_deref())
            .filter(|sha| !sha.is_empty())
    }

    /// Required-check name, status and conclusion from the last full read.
    /// Empty when that read has not been cached.
    pub(in crate::executor::automation::vcs) fn cached_required_poll_identities(
        &self,
    ) -> Vec<(String, String, String)> {
        self.cached_required_checks
            .as_ref()
            .map(|checks| {
                checks
                    .checks
                    .iter()
                    .filter_map(StatusCheck::poll_identity)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The existing branch-policy refinement, if it ran. This retains only
    /// what this wait already parsed; it is not a policy payload or emission proof.
    pub(in crate::executor::automation::vcs) fn diagnostic(&self) -> Value {
        json!({
            "awaiting_policy_checks": self.awaiting_policy_checks(),
            "forge_holds_pending": self.forge_holds_pending(),
            "policy_read": self.policy_observation,
        })
    }

    /// What a wait that ends here was still waiting for, for its stop reason.
    pub(in crate::executor::automation::vcs) fn timeout_note(&self) -> String {
        match &self.last {
            UnreportedWait::None => String::new(),
            UnreportedWait::Missing(names) => format!(
                " (required checks the head has not reported: {})",
                names.join(", ")
            ),
            UnreportedWait::Pending(names) => {
                format!(" (required checks still pending: {})", names.join(", "))
            }
            UnreportedWait::RollupPending(names) => {
                format!(" (checks still running: {})", names.join(", "))
            }
            UnreportedWait::Unsettled(why) => format!(
                " (the head reported no pending required check and branch policy is \
                 unreadable: {why})"
            ),
            UnreportedWait::LaggingMergeState => " (the provider still reports the pull \
                 request BLOCKED although no required check is missing or pending)"
                .to_string(),
            UnreportedWait::OwedHosted(names) => format!(
                " (hosted checks the review owed the pull request, without an explicit \
                 success: {})",
                names.join(", ")
            ),
            UnreportedWait::ChecksWithoutBranchRule { names, base } => format!(
                " (checks still pending: {}; {})",
                names.join(", "),
                super::configured_gate::base_requires_none(base)
            ),
            UnreportedWait::InconsistentEvidence(names) => format!(
                " (check evidence disagreed between reads of the same head: {})",
                names.join(", ")
            ),
        }
    }

    /// Failed checks that actually gate owner landing under the latest
    /// observed policy: required and review-owed failures only. When branch
    /// policy was not collected or the base requires no status checks, every
    /// failed check remains gating.
    pub(in crate::executor::automation::vcs) fn gating_failed_checks(
        &self,
        status: &PullRequestStatus,
        owed: &[String],
    ) -> Vec<(Option<String>, String)> {
        self.observed_policy.gating_failed_checks(status, owed)
    }

    /// Bounded, redacted landing-record projection distinguishing required,
    /// review-owed and optional checks from the latest gate observation.
    pub(in crate::executor::automation::vcs) fn check_categories_diagnostic(
        &self,
        status: &PullRequestStatus,
        owed: &[String],
    ) -> Value {
        self.observed_policy
            .diagnostic(status, owed, self.required_read_reused)
    }

    /// Record required checks the configured union still has in flight.
    pub(in crate::executor::automation::vcs) fn note_configured_pending(
        &mut self,
        names: Vec<String>,
    ) {
        self.last = UnreportedWait::Pending(names);
    }

    /// Record head checks still running when the base requires none.
    pub(in crate::executor::automation::vcs) fn note_unrequired_base_pending(
        &mut self,
        names: Vec<String>,
        base: &str,
    ) {
        self.last = UnreportedWait::ChecksWithoutBranchRule {
            names,
            base: base.to_string(),
        };
    }

    /// Record checks the status read reported and the head-bound read omitted.
    pub(in crate::executor::automation::vcs) fn note_inconsistent_evidence(
        &mut self,
        names: Vec<String>,
    ) {
        self.last = UnreportedWait::InconsistentEvidence(names);
    }

    /// The mergeable-head policy gate refused this observation.
    pub(in crate::executor::automation::vcs) fn refuse_configured_policy(&mut self) {
        self.configured_policy_refusal = true;
    }

    pub(super) fn note_merge_base(&mut self, evidence: super::base_guard::MergeBaseEvidence) {
        self.merge_base = Some(evidence);
    }

    pub(super) fn note_branch_rule_policy(
        &mut self,
        required_checks: RequiredChecks,
        configured: Vec<RequiredGate>,
    ) {
        self.observed_policy = ObservedCheckPolicy::BranchRules {
            required_checks,
            configured,
        };
    }

    pub(super) fn note_unrequired_base_policy(&mut self, required_checks: RequiredChecks) {
        self.observed_policy =
            ObservedCheckPolicy::AllReportedWithoutBranchRule { required_checks };
    }

    /// Drop cached required-check and base-tip evidence after the base tip
    /// advances, so the next completion poll rereads everything afresh.
    pub(in crate::executor::automation::vcs) fn invalidate_base_evidence(&mut self) {
        self.merge_base = None;
        self.cached_required_checks = None;
        self.cached_required_observation = json!({"state":"not_collected"});
    }
}

/// Why a BLOCKED head's check wait could not be refined. Displays as its
/// reason; `cause` is the provider read that failed, when one did, so a stop
/// built from the reason keeps that failure's class.
pub(in crate::executor::automation::vcs) struct CheckWaitRefusal {
    reason: String,
    cause: Option<Box<OrbitError>>,
    refusal: Option<DeliveryRefusal>,
}

impl CheckWaitRefusal {
    /// A provider read failed before a verdict. A delivery refusal on `error`
    /// stays that refusal.
    pub(in crate::executor::automation::vcs) fn from_cause(error: OrbitError) -> Self {
        Self::unread(error.to_string(), error)
    }

    /// [`Self::from_cause`] with a `reason` that says which read failed.
    pub(super) fn unread(reason: String, cause: OrbitError) -> Self {
        Self {
            reason,
            cause: Some(Box::new(cause)),
            refusal: None,
        }
    }

    /// The error `wrap` renders from the reason, carrying the class of the
    /// failed provider read behind it.
    pub(in crate::executor::automation::vcs) fn into_error(
        self,
        wrap: impl FnOnce(&str) -> OrbitError,
    ) -> OrbitError {
        let wrapper = wrap(&self.reason);
        let refusal = self.refusal.or(match self.cause.as_deref() {
            Some(OrbitError::DeliveryRefused { refusal, .. }) => Some(*refusal),
            _ => None,
        });
        if let Some(refusal) = refusal {
            let throttle = self
                .cause
                .as_deref()
                .and_then(OrbitError::private_vcs_failure)
                .and_then(|failure| failure.read_throttle.as_ref());
            return operations::process::carry_read_hold(throttle, wrapper, refusal);
        }
        match &self.cause {
            Some(cause) => operations::carry_class(cause, wrapper),
            None => wrapper,
        }
    }
}

impl From<String> for CheckWaitRefusal {
    fn from(reason: String) -> Self {
        Self {
            reason,
            cause: None,
            refusal: None,
        }
    }
}

impl From<BlockedCheckRefusal> for CheckWaitRefusal {
    fn from(reason: BlockedCheckRefusal) -> Self {
        Self {
            reason: reason.to_string(),
            cause: None,
            refusal: reason.delivery_refusal(),
        }
    }
}

impl From<&str> for CheckWaitRefusal {
    fn from(reason: &str) -> Self {
        reason.to_string().into()
    }
}

impl std::fmt::Display for CheckWaitRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.reason)
    }
}

/// Require green required checks even on a provider-reported mergeable head.
/// Refine BLOCKED from authenticated current policy on the observed head,
/// an actually running owner-owed check, or an owner rollup still running
/// after policy rules out failed gates. A completed neutral/skipped result
/// is never pending. An absent check is pending only
/// while current branch policy names it as required [ORB-16339]; when that
/// policy is unreadable, `Owner` and `Completion` consumers get the bounded
/// unsettled-poll grace auto-fix already applies in its own verdict. When
/// readable policy names nothing missing or pending either and every
/// reported check explicitly succeeded, `Owner` and `Completion` consumers
/// get the same bounded grace, because the
/// provider's merge state can lag behind checks that have already passed.
/// This grants only another bounded observation
/// within the caller's deadline; only the provider's mergeable state can merge.
/// Owner landing also waits on a running rollup when neither required-check
/// view identifies a pending check, provided current policy reports no failure.
/// Completion without auto-fix never takes that wait: a running check that
/// policy does not require leaves the head BLOCKED, so it stops at once and
/// never reaches the pending dispatch that could arm auto-merge.
/// `None` performs the bounded immediate read used by zero-wait completion;
/// a watch always passes its original absolute deadline.
pub(in crate::executor::automation::vcs) fn checked_pr_state(
    view: &ReadView<'_>,
    workspace: &Path,
    pr: &str,
    status: &PullRequestStatus,
    wait: BlockedCheckWait<'_>,
    unreported: &mut UnreportedChecks,
    deadline_ms: Option<u64>,
) -> Result<PrMergeState, CheckWaitRefusal> {
    unreported.last = UnreportedWait::None;
    unreported.configured_policy_refusal = false;
    unreported.merge_base = None;
    unreported.forge_holds_pending = false;
    unreported.no_required_check_run = false;
    unreported.head_workflow_present = false;
    unreported.failed_workflow_runs.clear();
    unreported.required_observation = json!({"state":"not_collected"});
    unreported.policy_observation = json!({"state":"not_collected"});
    unreported.observed_policy = ObservedCheckPolicy::NotCollected;
    unreported.required_read_reused = false;
    let state = classify_pr_state(status);
    // A draft is already refused. Refining BLOCKED into a check wait would
    // hand it to auto-merge or repair [ORB-16342].
    if status.is_draft
        || !(matches!(state, PrMergeState::Mergeable)
            || (status.merge_state_status.as_deref() == Some("BLOCKED")
                && matches!(state, PrMergeState::Blocked(_))))
    {
        return Ok(state);
    }
    if status.state.as_deref() != Some("OPEN") {
        return Err("pull request state is unavailable for a blocked check wait".into());
    }
    let checks = blocked_checks(status).map_err(|reason| {
        let mut refusal = CheckWaitRefusal::from(reason);
        if has_failed_pr_check(status) {
            refusal.refusal = None;
        }
        refusal
    })?;
    let owed: &[String] = match wait {
        BlockedCheckWait::Owner(owed) => owed,
        BlockedCheckWait::Completion | BlockedCheckWait::AutoFix => &[],
    };
    let owed_pending = checks.iter().any(|check| {
        check.state == Some(CheckState::Pending) && owed.iter().any(|name| check.matches_name(name))
    });
    let owed_failed = checks.iter().any(|check| {
        (check.state == Some(CheckState::Failed) || check.owed_state == Some(CheckState::Failed))
            && owed.iter().any(|name| check.matches_name(name))
    });
    if matches!(wait, BlockedCheckWait::Completion)
        && !matches!(state, PrMergeState::Mergeable)
        && checks
            .iter()
            .any(|check| check.state == Some(CheckState::Failed))
    {
        return Ok(state);
    }
    // [ORB-24403] A required check still pending on the same head answers
    // this BLOCKED poll from the last head-verified answer: which checks
    // are required for a head does not change between polls, and Pending
    // authorizes nothing but another wait. Mergeable heads, a changed
    // head, a failed cached-required or review-owed check, and polls whose
    // rollup no longer shows a cached-required pending check all read fresh
    // below.
    if matches!(state, PrMergeState::Blocked(_)) {
        if unreported
            .cached_required_checks
            .as_ref()
            .is_some_and(|cached| status.head_sha.as_deref() != Some(cached.head_sha.as_str()))
        {
            unreported.cached_required_checks = None;
            unreported.cached_required_observation = json!({"state":"not_collected"});
        }
        let cached_pending = (!owed_failed)
            .then(|| {
                unreported.cached_required_checks.as_ref().filter(|cached| {
                    let cached_required_failed = checks.iter().any(|check| {
                        check.state == Some(CheckState::Failed)
                            && check.name.as_deref().is_some_and(|name| {
                                cached.requires(check.workflow_name.as_deref(), name)
                            })
                    });
                    !cached_required_failed
                        && checks.iter().any(|check| {
                            check.state == Some(CheckState::Pending)
                                && check.name.as_deref().is_some_and(|name| {
                                    cached.requires(check.workflow_name.as_deref(), name)
                                })
                        })
                })
            })
            .flatten()
            .cloned();
        if let Some(cached) = cached_pending {
            unreported.note_branch_rule_policy(cached, Vec::new());
            unreported.required_read_reused = true;
            let mut observation = unreported.cached_required_observation.clone();
            observation["reused"] = json!(true);
            unreported.required_observation = observation;
            unreported.forge_holds_pending = !owed_pending;
            return Ok(PrMergeState::Pending);
        }
    }
    let mut required_input = json!({"pr":pr,"workspace_path":workspace.to_string_lossy()});
    if let Some(deadline_ms) = deadline_ms {
        required_input["deadline_ms"] = json!(deadline_ms);
    }
    let response = view.required_checks(required_input);
    let required = RequiredChecks::observe_response(response, &mut unreported.required_observation)
        .map_err(|error| {
            // [ORB-21412] A persistently unavailable required-checks read is
            // inconclusive evidence, not a verdict on the PR: auto-fix holds
            // (retryable by the next pass) instead of stopping for good. A
            // transient transport failure keeps its class so completion's
            // observation hold (ForgeObservationUnavailable) still applies,
            // and a cause carrying its own typed refusal (for example a
            // completion-budget expiry) keeps that refusal [ORB-21436].
            let refusal = match wait {
                BlockedCheckWait::AutoFix
                    if !matches!(error, OrbitError::DeliveryRefused { .. })
                        && !error.private_vcs_failure().is_some_and(|failure| {
                            failure.class == PrivateVcsFailureClass::TransientObservation
                        }) =>
                {
                    Some(DeliveryRefusal::CheckEvidenceInconclusive)
                }
                _ => None,
            };
            CheckWaitRefusal {
                reason: format!("required-check evidence is unavailable: {error}"),
                cause: Some(Box::new(error)),
                refusal,
            }
        })?;
    if status.head_sha.as_deref() != Some(required.head_sha.as_str())
        || required.reported_head_sha.as_deref() != Some(required.head_sha.as_str())
    {
        unreported.required_observation["outcome"] = json!("head_mismatch");
        return Err("required-check evidence does not identify the current head".into());
    }
    unreported.required_observation["head_matches"] = json!(true);
    // Only a head-verified answer may answer a later poll.
    unreported.cached_required_checks = Some(required.clone());
    unreported.cached_required_observation = unreported.required_observation.clone();
    if !required.checks.is_empty() {
        unreported.note_branch_rule_policy(required.clone(), Vec::new());
    }
    let mut pending = false;
    let mut failed = None;
    for check in &required.checks {
        match check.state {
            Some(CheckState::Pending) => pending = true,
            Some(CheckState::Passed)
                if matches!(state, PrMergeState::Mergeable)
                    && check.owed_state != Some(CheckState::Passed)
                    && !required.never_failed(check) =>
            {
                // Branch protection accepts skipped/neutral conclusions, and
                // so does this gate for a check that never failed on this
                // head (a docs-only skip). Neither is a passing rerun of a
                // failed required check, and unreadable history cannot show
                // the check never failed. A refusal also prevents delegating
                // this head to auto-merge.
                failed = Some(format!(
                    "required check '{}' has no successful run on the current head",
                    check.name.as_deref().unwrap_or_default()
                ));
            }
            Some(CheckState::Passed) => {}
            Some(CheckState::Failed) => {
                let separate_pass = required.separate_pass(
                    required
                        .failed_checks()
                        .filter(|failure| failure.check.is_same_check(check)),
                );
                failed = Some(format!(
                    "required check '{}' {}",
                    check.name.as_deref().unwrap_or_default(),
                    describe_failure("failed", separate_pass)
                ));
            }
            None => {
                unreported.required_observation["outcome"] = json!("unreadable_state");
                return Err("required-check evidence is unreadable".into());
            }
        }
    }
    if pending || owed_pending {
        // Only a BLOCKED head waiting on its required checks is held by the
        // forge; an owed check is a local requirement it never enforces.
        unreported.forge_holds_pending =
            pending && !owed_pending && matches!(state, PrMergeState::Blocked(_));
        return Ok(PrMergeState::Pending);
    }
    if let Some(reason) = failed {
        return Ok(PrMergeState::Blocked(reason.into()));
    }
    if matches!(state, PrMergeState::Mergeable) {
        return super::configured_gate::enforce(
            view,
            workspace,
            pr,
            status,
            &required,
            unreported,
            deadline_ms,
        );
    }
    // Auto-fix separates required and optional failures in its own route, and
    // a failed review-owed check stops owner landing directly for recovery.
    if (matches!(wait, BlockedCheckWait::AutoFix)
        && checks
            .iter()
            .any(|check| check.state == Some(CheckState::Failed)))
        || owed_failed
    {
        return Ok(state);
    }
    let missing = unreported_required_checks(view, workspace, pr, status, deadline_ms);
    if let Ok(assessment) = &missing
        && !assessment.failed_workflow_runs.is_empty()
    {
        unreported.failed_workflow_runs = assessment.failed_workflow_runs.clone();
        return Ok(PrMergeState::Blocked(
            workflow_failure::failed_workflow_diagnosis(&assessment.failed_workflow_runs[0]).into(),
        ));
    }
    unreported.policy_observation = match &missing {
        Ok(assessment) => json!({"state":"collected", "missing_checks":
            diagnostics::collection(&assessment.missing, |name| diagnostics::text(name)),
            "pending_checks":
            diagnostics::collection(&assessment.pending, |name| diagnostics::text(name))}),
        Err(why) => {
            json!({"state":"unreadable", "reason":diagnostics::text(&why.to_string())})
        }
    };
    match missing {
        Ok(assessment) => {
            if !required.checks.is_empty() || !assessment.required.is_empty() {
                unreported.note_branch_rule_policy(required.clone(), assessment.required.clone());
            } else {
                unreported.note_unrequired_base_policy(required.clone());
            }
            if !assessment.failed.is_empty() {
                return Ok(PrMergeState::Blocked(
                    format!("required check '{}' failed", assessment.failed[0]).into(),
                ));
            }
            if !assessment.missing.is_empty() || !assessment.pending.is_empty() {
                unreported.head_workflow_present = assessment.head_workflow_present;
                unreported.no_required_check_run = assessment.every_required_missing
                    && assessment.pending.is_empty()
                    && assessment.failed.is_empty()
                    && required.checks.is_empty();
                unreported.last = if assessment.missing.is_empty() {
                    UnreportedWait::Pending(assessment.pending)
                } else {
                    UnreportedWait::Missing(assessment.missing)
                };
                return Ok(PrMergeState::Pending);
            }
            let gating_failed = unreported.gating_failed_checks(status, owed);
            if !gating_failed.is_empty() {
                return if unreported.observed_policy.has_branch_rules() {
                    Ok(PrMergeState::Blocked(
                        format!("required check '{}' failed", gating_failed[0].1).into(),
                    ))
                } else {
                    Ok(state)
                };
            }
            let optional_failed = unreported
                .observed_policy
                .optional_failed_names(status, owed);
            // The rollup can report checks still running before either policy
            // view identifies them as required. Owner landing may keep
            // observing within its existing deadline, but BLOCKED grants no
            // merge authority. Completion without auto-fix stops instead.
            // A failed policy gate still keeps its refusal.
            if matches!(wait, BlockedCheckWait::Owner(_))
                && optional_failed.is_empty()
                && checks
                    .iter()
                    .any(|check| check.state == Some(CheckState::Pending))
            {
                let running: Vec<String> = checks
                    .iter()
                    .filter(|check| check.state == Some(CheckState::Pending))
                    .map(StatusCheck::display_name)
                    .collect();
                unreported.last = UnreportedWait::RollupPending(running);
                return Ok(PrMergeState::Pending);
            }
            // Nothing is owed and every required check explicitly succeeded,
            // yet the provider still reads BLOCKED: its merge state can lag
            // seconds behind the last required check going green [ORB-22350].
            // Re-poll it for the same bounded grace an unreadable policy gets,
            // within the caller's existing deadline (this branch is only
            // reached with one); a genuine block still returns BLOCKED after
            // the bound and is never bypassed. Auto-fix keeps its own
            // unsettled grace.
            let required_passed = (!required.checks.is_empty()
                && required
                    .checks
                    .iter()
                    .all(|check| check.owed_state == Some(CheckState::Passed)))
                || (!assessment.required.is_empty()
                    && checks.iter().any(|check| {
                        unreported.observed_policy.is_required(check)
                            && check.owed_state == Some(CheckState::Passed)
                    }));
            let rollup_ready_for_lag = if optional_failed.is_empty() {
                !checks.is_empty()
                    && checks
                        .iter()
                        .all(|check| check.owed_state == Some(CheckState::Passed))
            } else {
                matches!(wait, BlockedCheckWait::Owner(_))
                    && checks.iter().any(|check| {
                        unreported.observed_policy.is_required(check)
                            && check.owed_state == Some(CheckState::Passed)
                    })
                    && checks.iter().all(|check| {
                        if unreported.observed_policy.is_required_on(status, check)
                            || ObservedCheckPolicy::is_review_owed(check, owed)
                        {
                            check.owed_state == Some(CheckState::Passed)
                        } else {
                            check.owed_state == Some(CheckState::Passed)
                                || check.state == Some(CheckState::Failed)
                        }
                    })
            };
            match wait {
                BlockedCheckWait::Owner(_) | BlockedCheckWait::Completion
                    if required_passed
                        && rollup_ready_for_lag
                        && unreported.lagging_blocked_polls < UNSETTLED_BLOCKED_POLLS =>
                {
                    unreported.lagging_blocked_polls += 1;
                    unreported.last = UnreportedWait::LaggingMergeState;
                    Ok(PrMergeState::Pending)
                }
                BlockedCheckWait::Owner(_) if !optional_failed.is_empty() => {
                    Ok(PrMergeState::Blocked(PrMergeBlock::held(
                        format!(
                            "required reviews or checks are not satisfied (only optional check(s) failed: {})",
                            optional_failed.join(", ")
                        ),
                        DeliveryRefusal::RequirementsUnsatisfied,
                    )))
                }
                _ => Ok(state),
            }
        }
        // Auto-fix applies the same grace in its own BLOCKED verdict.
        Err(why) => {
            let optional_failed = unreported
                .observed_policy
                .optional_failed_names(status, owed);
            let optional_only_owner = matches!(wait, BlockedCheckWait::Owner(_))
                && unreported.observed_policy.has_branch_rules()
                && !optional_failed.is_empty()
                && unreported.gating_failed_checks(status, owed).is_empty();
            if optional_only_owner && matches!(why, CurrentGatesError::NoWaitBudget) {
                return Ok(PrMergeState::Blocked(PrMergeBlock::held(
                    format!(
                        "required reviews or checks are not satisfied (only optional check(s) failed: {})",
                        optional_failed.join(", ")
                    ),
                    DeliveryRefusal::RequirementsUnsatisfied,
                )));
            }
            match wait {
                BlockedCheckWait::Owner(_) | BlockedCheckWait::Completion
                    if unreported.unsettled_polls < UNSETTLED_BLOCKED_POLLS =>
                {
                    unreported.unsettled_polls += 1;
                    unreported.last = UnreportedWait::Unsettled(why.to_string());
                    Ok(PrMergeState::Pending)
                }
                BlockedCheckWait::Owner(_) if optional_only_owner => {
                    Ok(PrMergeState::Blocked(PrMergeBlock::held(
                        format!(
                            "required reviews or checks are not satisfied (only optional check(s) failed: {}; branch policy is unreadable: {why})",
                            optional_failed.join(", ")
                        ),
                        DeliveryRefusal::RequirementsUnsatisfied,
                    )))
                }
                _ => Ok(state),
            }
        }
    }
}

/// The checks current branch policy requires that the observed head has not
/// reported at all, and those it reported still running, from the same
/// authenticated current-gates read a base update is held to. A check the
/// head reported, in any state, is not missing.
fn unreported_required_checks(
    view: &ReadView<'_>,
    workspace: &Path,
    pr: &str,
    status: &PullRequestStatus,
    deadline_ms: Option<u64>,
) -> Result<PolicyGates, CurrentGatesError> {
    let deadline_ms = deadline_ms.ok_or(CurrentGatesError::NoWaitBudget)?;
    let (Some(head), Some(branch), Some(base)) = (
        status.head_sha.as_deref(),
        status.head_branch.as_deref(),
        status.base_branch.as_deref(),
    ) else {
        return Err(CurrentGatesError::NoHeadAndBase);
    };
    read_current_gates(
        view,
        json!({
            "workspace_path":workspace.to_string_lossy(),"pr":pr,"head_sha":head,
            "head_branch":branch,"base_branch":base,"deadline_ms":deadline_ms,
        }),
    )?
    .into_policy()
}

/// [ORB-34907] Hold a head the provider reports mergeable until every hosted
/// check the before-landing review owed the pull request reports an explicit
/// success. Branch protection counts a skipped or neutral required check as
/// satisfied, but the review left that job to run, not to be skipped, so the
/// head keeps waiting within the caller's budget instead of merging. A failed
/// or unreadable owed check blocks. Any state other than mergeable, and an
/// empty `owed`, pass through.
pub(in crate::executor::automation::vcs) fn hold_for_owed_hosted_checks(
    status: &PullRequestStatus,
    state: PrMergeState,
    owed: &[String],
    unreported: &mut UnreportedChecks,
) -> PrMergeState {
    if !matches!(state, PrMergeState::Mergeable) {
        return state;
    }
    match Requirements(owed).verify(status) {
        OwedHostedChecks::Passed => state,
        OwedHostedChecks::Waiting(names) => {
            unreported.last = UnreportedWait::OwedHosted(names);
            PrMergeState::Pending
        }
        OwedHostedChecks::Failed(reason) => PrMergeState::Blocked(reason.into()),
    }
}

/// For each owner-owed check name that matched a check run only through its
/// `<workflow> / <job>` display name on the full pull-request status read,
/// record its bare check-run name when that bare name is unique among check
/// runs in the rollup. Exact matches need no alias, and ambiguous or absent
/// names stay unaliased so lightweight polling never guesses a `" / "` split.
fn owed_check_run_aliases(checks: &[StatusCheck], owed: &[String]) -> BTreeMap<String, String> {
    let mut bare_counts: BTreeMap<&str, usize> = BTreeMap::new();
    for check in checks {
        if check.is_check_run
            && let Some(name) = check.name.as_deref()
        {
            *bare_counts.entry(name).or_insert(0) += 1;
        }
    }
    let mut aliases = BTreeMap::new();
    for raw_owed in owed {
        let owed_name = raw_owed.trim();
        if owed_name.is_empty() {
            continue;
        }
        let mut matched_bare: Option<&str> = None;
        let mut skip = false;
        for check in checks {
            if !check.is_check_run || !check.matches_name(owed_name) {
                continue;
            }
            let Some(bare) = check.name.as_deref() else {
                continue;
            };
            if bare == owed_name || bare_counts.get(bare).copied().unwrap_or(0) != 1 {
                skip = true;
                break;
            }
            if let Some(prev) = matched_bare
                && prev != bare
            {
                skip = true;
                break;
            }
            matched_bare = Some(bare);
        }
        if !skip && let Some(bare) = matched_bare {
            aliases.insert(owed_name.to_string(), bare.to_string());
        }
    }
    aliases
}
