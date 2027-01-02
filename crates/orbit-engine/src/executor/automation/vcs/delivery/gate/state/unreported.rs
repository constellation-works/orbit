use orbit_types::workflow::RequiredGate;
use serde_json::{Value, json};

use super::checked::owed_check_run_aliases;
use crate::executor::automation::vcs::delivery::gate::check_category::ObservedCheckPolicy;
use crate::executor::automation::vcs::delivery::gate::{base_guard, configured_gate};
use crate::executor::automation::vcs::pr::PendingCheckTarget;
use crate::executor::automation::vcs::pr::answer::{
    CheckState, PullRequestStatus, RequiredChecks, StatusCheck,
};

/// Polls a `BLOCKED` head with no failed and no running check is waited on
/// before it counts as blocked: a freshly published head can report no
/// checks until the provider queues them.
pub(in crate::executor::automation::vcs::delivery) const UNSETTLED_BLOCKED_POLLS: u32 = 4;

/// [ORB-16339] Why the last observation of a BLOCKED head waited although the
/// head reported nothing pending and nothing failed.
pub(super) enum UnreportedWait {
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
    pub(super) last: UnreportedWait,
    /// Latest required-check observation; diagnostic only, never authority.
    pub(in crate::executor::automation::vcs) required_observation: Value,
    pub(super) policy_observation: Value,
    /// Observations waited on while branch policy was unreadable.
    pub(super) unsettled_polls: u32,
    /// Observations waited on while the provider merge state lagged
    /// behind checks that had already passed.
    pub(super) lagging_blocked_polls: u32,
    /// [ORB-23812] The last observation found no run, queued or otherwise,
    /// of any check current branch policy requires on the head.
    pub(super) no_required_check_run: bool,
    /// [ORB-24457] The forge adapter reported a workflow run for this head,
    /// in any state. A missing answer is false, so a scripted host that omits
    /// the field keeps the dropped-event path.
    pub(super) head_workflow_present: bool,
    /// Adapter-verified workflow failures whose protected checks never ran.
    pub(in crate::executor::automation::vcs::delivery) failed_workflow_runs:
        Vec<orbit_types::workflow::PrInfrastructureEvidence>,
    /// Last head-verified required-check answer, reused only to answer
    /// "a required check is still pending" on a later BLOCKED poll of the
    /// same head. Never consulted on a Mergeable head, so the fresh
    /// failed-history guard before a merge request is unaffected.
    pub(super) cached_required_checks: Option<RequiredChecks>,
    /// Observation captured with `cached_required_checks`; diagnostic
    /// only, restored (marked reused) when the cache answers a poll.
    pub(super) cached_required_observation: Value,
    /// The mergeable-head policy gate refused. Owner landing must not rerun
    /// or refresh the base out of that refusal.
    pub(super) configured_policy_refusal: bool,
    /// The base and its required-check policy as the latest mergeable
    /// verdict read them. A merge confirms both are unchanged first.
    pub(super) merge_base: Option<base_guard::MergeBaseEvidence>,
    /// The latest Pending verdict is a required check the forge itself
    /// holds a BLOCKED head on. Any other Pending is held only locally, so
    /// the forge would merge it without waiting.
    pub(super) forge_holds_pending: bool,
    /// Policy classification established by the latest `checked_pr_state`
    /// observation, separating required, review-owed and optional checks.
    pub(super) observed_policy: ObservedCheckPolicy,
    /// `observed_policy` comes from an earlier poll's required-check answer,
    /// so the current `pr.status` is the newer read.
    pub(super) required_read_reused: bool,
    /// The latest `checked_pr_state` observation fetched and head-verified
    /// `cached_required_checks` itself. Unset when it returned before that
    /// read, leaving an earlier poll's answer in the cache.
    pub(super) required_read_fresh: bool,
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
            required_read_fresh: false,
        }
    }

    /// Whether the forge itself holds the head on the pending required
    /// checks, so its auto-merge would wait for them too.
    pub(in crate::executor::automation::vcs) fn forge_holds_pending(&self) -> bool {
        self.forge_holds_pending
    }

    /// Fresh head-verified required-checks answer read on the current poll
    /// (never a cached answer reused across polls).
    pub(in crate::executor::automation::vcs) fn fresh_required_checks(
        &self,
        head_sha: Option<&str>,
    ) -> Option<&RequiredChecks> {
        if !self.required_read_fresh {
            return None;
        }
        let head = head_sha?;
        self.cached_required_checks.as_ref().filter(|checks| {
            checks.head_sha == head && checks.reported_head_sha.as_deref() == Some(head)
        })
    }

    /// The base and policy the latest mergeable verdict was judged against.
    pub(in crate::executor::automation::vcs) fn merge_base(
        &self,
    ) -> Option<&base_guard::MergeBaseEvidence> {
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
                configured_gate::base_requires_none(base)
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

    /// Record review-owed hosted checks that have not reported an explicit success.
    pub(in crate::executor::automation::vcs) fn note_owed_hosted(&mut self, names: Vec<String>) {
        self.last = UnreportedWait::OwedHosted(names);
    }

    /// The mergeable-head policy gate refused this observation.
    pub(in crate::executor::automation::vcs) fn refuse_configured_policy(&mut self) {
        self.configured_policy_refusal = true;
    }

    pub(in crate::executor::automation::vcs::delivery::gate) fn note_merge_base(
        &mut self,
        evidence: base_guard::MergeBaseEvidence,
    ) {
        self.merge_base = Some(evidence);
    }

    pub(in crate::executor::automation::vcs::delivery::gate) fn note_branch_rule_policy(
        &mut self,
        required_checks: RequiredChecks,
        configured: Vec<RequiredGate>,
    ) {
        self.observed_policy = ObservedCheckPolicy::BranchRules {
            required_checks,
            configured,
        };
    }

    pub(in crate::executor::automation::vcs::delivery::gate) fn note_unrequired_base_policy(
        &mut self,
        required_checks: RequiredChecks,
    ) {
        self.observed_policy =
            ObservedCheckPolicy::AllReportedWithoutBranchRule { required_checks };
    }

    /// Drop cached required-check and base-tip evidence after the base tip
    /// advances, so the next completion poll rereads everything afresh.
    pub(in crate::executor::automation::vcs) fn invalidate_base_evidence(&mut self) {
        self.merge_base = None;
        self.required_read_fresh = false;
        self.cached_required_checks = None;
        self.cached_required_observation = json!({"state":"not_collected"});
    }
}
