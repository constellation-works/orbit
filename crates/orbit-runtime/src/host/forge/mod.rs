//! The forge a task's terminal decision closes Orbit-authored PRs through.
//!
//! When a task lands, is rejected or is archived, Core closes the delivery
//! and `[BLOCKED]` PRs Orbit opened for it (`app::task::pr_closure`),
//! and an owner drain checks a dead delivery leaf's PR is still open before
//! it adopts the leaf. When an operator merges a task's delivery PR outside
//! Orbit, Core settles the task from that merge
//! (`app::task::external_merge`). The blocked-task triage re-requests
//! the failed checks on a blocked task's PR head. Those policies only need a few
//! forge operations, so they reach them through [`TaskPrForge`] rather than
//! the `gh` CLI directly: production uses [`GhTaskPrForge`], and fixtures
//! inject a fake forge. A resident holding the merge right lands a task's
//! delivery PR through it (`app::task::external_merge`). No operation
//! deletes a branch.

mod bubblewrap_coverage;
pub mod refresh;
mod rerun;
mod review_delivery;
mod rollup;

use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_engine::CheckState;
use orbit_exec::ExecRequest;
use orbit_types::plugin::is_full_commit_id;
use orbit_types::workflow::MergeMessage;
use serde_json::Value;
use std::path::Path;
use std::sync::Arc;

/// How a request to refresh a pull request's head with its base branch ended;
/// shared with the delivery pipeline's base-inherited refresh [ORB-26860].
pub use orbit_types::workflow::PullRequestRefreshOutcome;
pub use refresh::{BaseMergeInspection, inspect_base_merge};
pub use review_delivery::{ReviewDelivery, ReviewDeliveryHead};

/// The forge drives a task's own pull request through leasing, landing, merge
/// and its terminal close, so it spends the host's GitHub quota as delivery.
pub(super) const FORGE_QUOTA_CALLER: orbit_tools::github_quota::GithubCaller =
    orbit_tools::github_quota::GithubCaller::Delivery;

/// The forge assigns its merge, merge-method and CI rerun requests to the
/// mutation class, which may spend the Core delivery reserve. GraphQL requests
/// have no delivery reserve to spend, and an exhaustion hold still blocks them.
pub(super) const FORGE_MUTATION_QUOTA_CALLER: orbit_tools::github_quota::GithubCaller =
    orbit_tools::github_quota::GithubCaller::DeliveryMutation;

/// One open pull request as the closure policy matches it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ForgePullRequest {
    /// Provider PR number.
    pub number: u64,
    /// Head branch name.
    pub head_branch: String,
    /// PR description.
    pub body: String,
    /// Login of the PR's author.
    pub author: String,
}

/// One merged pull request as external-merge settlement matches it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergedPullRequest {
    /// The fields an open pull request is matched by.
    pub pull: ForgePullRequest,
    /// The forge URL, which identifies the repository as well as the number.
    pub url: String,
    /// The branch it merged into.
    pub base_branch: String,
    /// The PR head observed after merge, including an operator's rebase.
    pub head_sha: String,
    /// The commit it merged as.
    pub merge_commit: String,
    /// When the forge merged the pull request.
    pub merged_at: DateTime<Utc>,
}

/// State of the PR a lease's branch or explicit `#number` binds to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeasePullRequest {
    pub number: u64,
    pub base_branch: String,
    pub merged: bool,
}

/// What holds an open pull request back from merging, as an out-of-run
/// auto-fix repair reads it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PullRequestBlockers {
    /// The fields an Orbit pull request is matched by.
    pub pull: ForgePullRequest,
    /// The head commit the answer describes.
    pub head_sha: String,
    /// The branch conflicts with its base.
    pub conflicting: bool,
    /// Required checks on the head that failed, by name.
    pub failed_required_checks: Vec<String>,
    /// Required checks on the head that have not finished, by name.
    pub pending_required_checks: Vec<String>,
    /// Required checks on the head that passed, skipped or ended neutral, by
    /// name. When `failed_required_checks` and `pending_required_checks` are
    /// also empty, an empty list means the head reports no required check
    /// (`requires_status_checks == Some(false)` distinguishes a repository with
    /// none configured from missing check runs).
    pub passed_required_checks: Vec<String>,
    /// The subset of `passed_required_checks` that did not report an explicit
    /// success: a completed check that was skipped or ended neutral. Branch
    /// protection accepts these, but a hosted job a review owed the pull
    /// request must not be one of them [ORB-34907].
    pub inconclusive_required_checks: Vec<String>,
    /// Configured required check names (classic branch protection, or a
    /// ruleset when readable) that no required context on the head reported
    /// at all, so they are neither passed, failed nor pending above. A head
    /// whose reported required checks are all green still lacks these.
    pub unreported_required_checks: Vec<String>,
    /// Whether the PR's base branch requires any status checks when known
    /// (`Some(false)` when neither branch protection nor rulesets require any).
    /// `None` means the complete policy could not be read, even if a check reported.
    pub requires_status_checks: Option<bool>,
    /// Why the base branch's rulesets could not be read (the provider call
    /// failed or answered unparseably), when that left
    /// `requires_status_checks` unknown. An outage says nothing about the
    /// candidate; a policy the forge read but could not interpret leaves
    /// this `None`.
    pub policy_read_failure: Option<String>,
}

/// A base branch's tip and whether every required check passed there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BaseBranchChecks {
    /// The commit the branch points at, which the answer describes.
    pub tip_sha: String,
    /// Every check the branch requires passed on `tip_sha` (any reported
    /// check, when the branch requires none).
    pub green: bool,
}

/// Open pull request state needed for an operator's failure-handoff landing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandoffLandingPullRequest {
    /// Exact head and required checks, with known mergeability.
    pub blockers: PullRequestBlockers,
    /// Destination branch.
    pub base_branch: String,
    /// Whether the author still marks the pull request as a draft.
    pub draft: bool,
}

/// Outcomes of requests made to rerun failed workflow jobs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckRerunOutcome {
    /// Successfully acknowledged workflow requests, including their run IDs.
    pub requested: Vec<(u64, String)>,
    /// The first request whose outcome could not be confirmed, and its error.
    pub uncertain: Option<(u64, String, String)>,
}

/// The known outcome of an attempted pull request merge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PullRequestMergeOutcome {
    /// The forge merged it synchronously.
    Merged {
        /// The commit it merged as.
        merge_commit: String,
    },
    /// No merge request was sent.
    NotSent {
        /// The reason the request could not be sent.
        reason: String,
    },
    /// The forge refused it, so nothing merged: branch protection, a moved
    /// head, a method the repository forbids or a caller it does not permit.
    Refused {
        /// The forge's own reason.
        reason: String,
    },
}

/// Forge operations behind closing a task's PRs on a terminal decision,
/// settling a task from its merged delivery PR, landing one, and finding the
/// merge blockers an out-of-run auto-fix repairs.
pub trait TaskPrForge: Send + Sync {
    /// Exact test passes recorded by hosted Linux CI for this PR and head.
    /// `final_pass` permits Core-resource reads to spend the Core delivery
    /// reserve immediately before merge; GraphQL has no delivery reserve.
    fn hosted_bubblewrap_tests(
        &self,
        _repo_root: &Path,
        _number: u64,
        _head: &str,
        _final_pass: bool,
    ) -> Result<Option<orbit_types::workflow::ObservedEvidence>, OrbitError> {
        Ok(None)
    }

    /// The PR for this binding, including an unmerged PR. `None` proves the
    /// branch has no PR; errors must never fall back to ancestry. The caller
    /// checks the returned base, rather than treating a different base as no PR.
    fn lease_pull_request(
        &self,
        _repo_root: &Path,
        _binding: &str,
    ) -> Result<Option<LeasePullRequest>, OrbitError> {
        Err(OrbitError::Execution("lease PR lookup unavailable".into()))
    }

    /// Every open pull request of the repository checked out at `repo_root`.
    fn open_pull_requests(&self, repo_root: &Path) -> Result<Vec<ForgePullRequest>, OrbitError>;

    /// Pull request `number` when it is open, read on its own so a
    /// repository with more open pull requests than one listing returns
    /// still answers. The default reads it from that listing.
    fn open_pull_request(
        &self,
        repo_root: &Path,
        number: u64,
    ) -> Result<Option<ForgePullRequest>, OrbitError> {
        Ok(self
            .open_pull_requests(repo_root)?
            .into_iter()
            .find(|pull| pull.number == number))
    }

    /// Verify the repository-qualified identity of an open pull request.
    fn open_pull_request_url(
        &self,
        _repo_root: &Path,
        _number: u64,
    ) -> Result<Option<String>, OrbitError> {
        Ok(None)
    }

    /// The repository's most recently merged pull requests. The default
    /// reports none: a forge that cannot read merges settles nothing.
    fn merged_pull_requests(
        &self,
        _repo_root: &Path,
    ) -> Result<Vec<MergedPullRequest>, OrbitError> {
        Ok(Vec::new())
    }

    /// Pull request `number` when it is merged, read on its own so a delivery
    /// merged before the latest listing still answers. The default reads it
    /// from that listing.
    fn merged_pull_request(
        &self,
        repo_root: &Path,
        number: u64,
    ) -> Result<Option<MergedPullRequest>, OrbitError> {
        Ok(self
            .merged_pull_requests(repo_root)?
            .into_iter()
            .find(|merged| merged.pull.number == number))
    }

    /// What holds pull request `number` back from merging, or `None` when it
    /// is not open or this forge cannot tell. GitHub's still-calculating
    /// `UNKNOWN` mergeability answer is reported as
    /// [`OrbitError::PullRequestMergeabilityUnknown`]. The default cannot tell,
    /// so a forge without it repairs nothing out of run. A caller that needs
    /// the required checks while mergeability is still calculating uses
    /// [`Self::pull_request_required_checks`].
    fn pull_request_blockers(
        &self,
        _repo_root: &Path,
        _number: u64,
    ) -> Result<Option<PullRequestBlockers>, OrbitError> {
        Ok(None)
    }

    /// Open state for an owner landing. Unsupported forges fail closed.
    fn handoff_landing_pull_request(
        &self,
        _repo_root: &Path,
        _number: u64,
    ) -> Result<Option<HandoffLandingPullRequest>, OrbitError> {
        Err(OrbitError::Execution(
            "handoff landing PR lookup unavailable".into(),
        ))
    }

    /// Required checks on open pull request `number`, without treating unknown
    /// mergeability as unread. `None` when the pull request is not open.
    /// `conflicting` is true only when the forge reports a conflict. The
    /// default asks [`Self::pull_request_blockers`], so a forge that has not
    /// separated the two still refuses while mergeability is unknown.
    fn pull_request_required_checks(
        &self,
        repo_root: &Path,
        number: u64,
    ) -> Result<Option<PullRequestBlockers>, OrbitError> {
        self.pull_request_blockers(repo_root, number)
    }

    /// Read required checks for a verified merge. The returned policy and
    /// rollup must describe that merge's head, source and target.
    fn merged_pull_request_checks(
        &self,
        _repo_root: &Path,
        _merge: &MergedPullRequest,
    ) -> Result<Option<PullRequestBlockers>, OrbitError> {
        Ok(None)
    }

    /// Current PR evidence for the owner-side review attention read. An
    /// unsupported forge returns no observation.
    fn review_delivery(
        &self,
        _repo_root: &Path,
        _number: u64,
        _deadline: std::time::Instant,
    ) -> Result<Option<ReviewDelivery>, OrbitError> {
        Ok(None)
    }

    /// The last cached review-delivery observation for pull request `number`,
    /// including one older than a live read's freshness window. Never calls
    /// the forge. `None` when this forge has no observation cached.
    fn cached_review_delivery(&self, _repo_root: &Path, _number: u64) -> Option<ReviewDelivery> {
        None
    }

    /// Observe the branch's tip and whether its required check rollup is
    /// green there. `None` when this forge cannot tell.
    fn base_branch_checks(
        &self,
        _repo_root: &Path,
        _branch: &str,
        _deadline: std::time::Instant,
    ) -> Result<Option<BaseBranchChecks>, OrbitError> {
        Ok(None)
    }

    /// Re-request the checks that failed on exactly commit `head_sha` of pull
    /// request `number`, returning acknowledged requests and any uncertain
    /// request. Errors must occur before a request is attempted; once one is
    /// attempted, return its outcome even if the transport fails. Nothing is
    /// re-requested for any other head. The default refuses before a request.
    fn rerun_failed_checks(
        &self,
        _repo_root: &Path,
        number: u64,
        _head_sha: &str,
    ) -> Result<CheckRerunOutcome, OrbitError> {
        Err(OrbitError::Execution(format!(
            "this forge cannot re-request the checks of pull request #{number}"
        )))
    }

    /// Merge pull request `number` at exactly commit `head_sha`, under every
    /// rule the forge enforces. An error means the outcome is unknown or no
    /// request was made; proven pre-send failures return
    /// [`PullRequestMergeOutcome::NotSent`], and a refusal the forge answered is
    /// [`PullRequestMergeOutcome::Refused`]. The default refuses before a
    /// request. A squash or merge commit carries `message`, Orbit's composed
    /// title and body, never the forge's default.
    fn merge_pull_request(
        &self,
        _repo_root: &Path,
        number: u64,
        _head_sha: &str,
        _message: &MergeMessage,
    ) -> Result<PullRequestMergeOutcome, OrbitError> {
        Ok(PullRequestMergeOutcome::NotSent {
            reason: format!("this forge cannot merge pull request #{number}"),
        })
    }

    /// Bring pull request `number`'s `head_branch` at `expected_head_sha` up
    /// to the tip of `base_branch` as one conflict-free merge commit, without
    /// rebasing, rewriting or force-pushing, starting required checks on the
    /// new head. Returns [`PullRequestRefreshOutcome::AlreadyUpToDate`] when
    /// the head already includes the base tip and
    /// [`PullRequestRefreshOutcome::Conflicting`] with the conflicting paths
    /// when the merge would conflict.
    fn update_pull_request_branch(
        &self,
        _repo_root: &Path,
        number: u64,
        _head_branch: &str,
        _base_branch: &str,
        _expected_head_sha: &str,
    ) -> Result<PullRequestRefreshOutcome, OrbitError> {
        Err(OrbitError::Execution(format!(
            "this forge cannot refresh pull request #{number}"
        )))
    }

    /// The login this machine's forge credentials act as, which is the
    /// identity Orbit opens its PRs under.
    fn authenticated_login(&self, repo_root: &Path) -> Result<String, OrbitError>;

    /// Close one pull request with `comment`, keeping its head branch.
    fn close_pull_request(
        &self,
        repo_root: &Path,
        number: u64,
        comment: &str,
    ) -> Result<(), OrbitError>;

    /// This forge over another environment snapshot, when it reads one. A
    /// fixture that injects its own environment rebinds the real `gh` forge,
    /// because `gh` gets only the snapshot's variables; substitutes answer
    /// `None` and stay as injected.
    #[cfg(any(test, feature = "test-support"))]
    fn with_env(&self, _env: &orbit_common::Env) -> Option<Arc<dyn TaskPrForge>> {
        None
    }
}

/// A forge with no PRs, for runtimes that are not bound to a repository.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoTaskPrForge;

impl TaskPrForge for NoTaskPrForge {
    fn lease_pull_request(
        &self,
        _repo_root: &Path,
        _binding: &str,
    ) -> Result<Option<LeasePullRequest>, OrbitError> {
        Ok(None)
    }

    fn open_pull_requests(&self, _repo_root: &Path) -> Result<Vec<ForgePullRequest>, OrbitError> {
        Ok(Vec::new())
    }

    fn authenticated_login(&self, _repo_root: &Path) -> Result<String, OrbitError> {
        Err(OrbitError::Execution(
            "no forge is bound to this runtime".to_string(),
        ))
    }

    fn close_pull_request(
        &self,
        _repo_root: &Path,
        number: u64,
        _comment: &str,
    ) -> Result<(), OrbitError> {
        Err(OrbitError::Execution(format!(
            "no forge is bound to this runtime to close pull request #{number}"
        )))
    }
}

/// GitHub through the `gh` CLI, run in the workspace checkout so `gh`
/// resolves the repository from its remotes. The argv lives in
/// `orbit_tools::github_cli`.
#[derive(Debug, Clone)]
pub struct GhTaskPrForge {
    env: orbit_common::Env,
    review_deliveries: review_delivery::ReviewDeliveryCache,
}

impl GhTaskPrForge {
    pub fn new(env: &orbit_common::Env) -> Self {
        Self {
            env: env.clone(),
            review_deliveries: review_delivery::ReviewDeliveryCache::shared(),
        }
    }
}

impl TaskPrForge for GhTaskPrForge {
    fn hosted_bubblewrap_tests(
        &self,
        repo_root: &Path,
        number: u64,
        head: &str,
        final_pass: bool,
    ) -> Result<Option<orbit_types::workflow::ObservedEvidence>, OrbitError> {
        bubblewrap_coverage::read(&self.env, repo_root, number, head, final_pass)
    }

    fn review_delivery(
        &self,
        repo_root: &Path,
        number: u64,
        deadline: std::time::Instant,
    ) -> Result<Option<ReviewDelivery>, OrbitError> {
        self.review_deliveries
            .read(&self.env, repo_root, number, deadline)
    }

    fn cached_review_delivery(&self, repo_root: &Path, number: u64) -> Option<ReviewDelivery> {
        self.review_deliveries.cached(repo_root, number)
    }

    fn base_branch_checks(
        &self,
        repo_root: &Path,
        branch: &str,
        deadline: std::time::Instant,
    ) -> Result<Option<BaseBranchChecks>, OrbitError> {
        review_delivery::read_base_branch_checks(&self.env, repo_root, branch, deadline)
    }

    fn lease_pull_request(
        &self,
        repo_root: &Path,
        binding: &str,
    ) -> Result<Option<LeasePullRequest>, OrbitError> {
        let entry = if let Some(number) = binding.strip_prefix('#') {
            let number = number.parse::<u64>().map_err(|_| {
                OrbitError::InvalidInput("lease PR binding must be #<number>".into())
            })?;
            view_pull_request(&self.env, repo_root, number)?
        } else {
            let stdout = task_forge_gh_request(
                &self.env,
                orbit_tools::github_cli::bound_branch_pull_request_request(binding),
                repo_root,
                "gh pr list",
            )?;
            let entries = orbit_tools::github_cli::parse_gh_json(&stdout, "gh pr list")?;
            let entries = entries.as_array().ok_or_else(|| {
                OrbitError::Execution("gh pr list did not return an array".into())
            })?;
            let Some(entry) = entries.first() else {
                return Ok(None);
            };
            entry.clone()
        };
        let state = entry
            .get("state")
            .and_then(Value::as_str)
            .filter(|state| {
                ["open", "closed", "merged"]
                    .iter()
                    .any(|known| state.eq_ignore_ascii_case(known))
            })
            .ok_or_else(|| {
                OrbitError::Execution("lease PR lookup returned no valid state".into())
            })?;
        Ok(Some(LeasePullRequest {
            number: entry.get("number").and_then(Value::as_u64).ok_or_else(|| {
                OrbitError::Execution("lease PR lookup returned no number".into())
            })?,
            base_branch: entry
                .get("baseRefName")
                .and_then(Value::as_str)
                .ok_or_else(|| OrbitError::Execution("lease PR lookup returned no base".into()))?
                .into(),
            merged: state.eq_ignore_ascii_case("merged"),
        }))
    }

    fn open_pull_requests(&self, repo_root: &Path) -> Result<Vec<ForgePullRequest>, OrbitError> {
        let stdout = task_forge_gh_request(
            &self.env,
            orbit_tools::github_cli::open_pull_requests_request(),
            repo_root,
            "gh pr list",
        )?;
        let entries = orbit_tools::github_cli::parse_gh_json(&stdout, "gh pr list")?;
        let entries = entries.as_array().ok_or_else(|| {
            OrbitError::Execution("gh pr list did not return an array".to_string())
        })?;
        Ok(entries.iter().filter_map(pull_request_from_json).collect())
    }

    fn open_pull_request(
        &self,
        repo_root: &Path,
        number: u64,
    ) -> Result<Option<ForgePullRequest>, OrbitError> {
        let entry = view_pull_request(&self.env, repo_root, number)?;
        if !has_state(&entry, "open") {
            return Ok(None);
        }
        pull_request_from_json(&entry).map(Some).ok_or_else(|| {
            OrbitError::Execution(format!(
                "gh pr view #{number} did not report its number, head branch and author"
            ))
        })
    }

    fn open_pull_request_url(
        &self,
        repo_root: &Path,
        number: u64,
    ) -> Result<Option<String>, OrbitError> {
        let entry = view_pull_request(&self.env, repo_root, number)?;
        Ok(
            (has_state(&entry, "open") && entry["number"].as_u64() == Some(number))
                .then(|| entry["url"].as_str().map(str::to_owned))
                .flatten(),
        )
    }

    fn merged_pull_requests(&self, repo_root: &Path) -> Result<Vec<MergedPullRequest>, OrbitError> {
        let stdout = task_forge_gh_request(
            &self.env,
            orbit_tools::github_cli::merged_pull_requests_request(),
            repo_root,
            "gh pr list",
        )?;
        let entries = orbit_tools::github_cli::parse_gh_json(&stdout, "gh pr list")?;
        let entries = entries.as_array().ok_or_else(|| {
            OrbitError::Execution("gh pr list did not return an array".to_string())
        })?;
        Ok(entries
            .iter()
            .filter_map(merged_pull_request_from_json)
            .collect())
    }

    fn merged_pull_request(
        &self,
        repo_root: &Path,
        number: u64,
    ) -> Result<Option<MergedPullRequest>, OrbitError> {
        let entry = view_pull_request(&self.env, repo_root, number)?;
        if !has_state(&entry, "merged") {
            return Ok(None);
        }
        merged_pull_request_from_json(&entry)
            .filter(|merged| merged.pull.number == number)
            .map(Some)
            .ok_or_else(|| {
                OrbitError::Execution(format!(
                    "gh pr view #{number} did not report matching identity and complete merge evidence"
                ))
            })
    }

    fn pull_request_blockers(
        &self,
        repo_root: &Path,
        number: u64,
    ) -> Result<Option<PullRequestBlockers>, OrbitError> {
        let Some((_, blockers)) = known_mergeability_blockers(&self.env, repo_root, number)? else {
            return Ok(None);
        };
        Ok(Some(blockers))
    }

    fn handoff_landing_pull_request(
        &self,
        repo_root: &Path,
        number: u64,
    ) -> Result<Option<HandoffLandingPullRequest>, OrbitError> {
        let Some((pull, blockers)) = known_mergeability_blockers(&self.env, repo_root, number)?
        else {
            return Ok(None);
        };
        let base_branch = pull
            .get("baseRefName")
            .and_then(Value::as_str)
            .filter(|base| !base.is_empty())
            .ok_or_else(|| unreadable_pull_request_blockers(number))?
            .to_string();
        let draft = pull
            .get("isDraft")
            .and_then(Value::as_bool)
            .ok_or_else(|| unreadable_pull_request_blockers(number))?;
        Ok(Some(HandoffLandingPullRequest {
            blockers,
            base_branch,
            draft,
        }))
    }

    fn pull_request_required_checks(
        &self,
        repo_root: &Path,
        number: u64,
    ) -> Result<Option<PullRequestBlockers>, OrbitError> {
        let Some(pull) = open_pull_request_document(&self.env, repo_root, number)? else {
            return Ok(None);
        };
        let mut blockers = pull_request_blockers_from_json(number, &pull).ok_or_else(|| {
            OrbitError::Execution(format!(
                "gh api graphql did not report the author, head and complete required \
                 checks of pull request #{number}"
            ))
        })?;
        populate_requires_status_checks(&self.env, repo_root, &pull, &mut blockers);
        Ok(Some(blockers))
    }

    fn merged_pull_request_checks(
        &self,
        repo_root: &Path,
        merge: &MergedPullRequest,
    ) -> Result<Option<PullRequestBlockers>, OrbitError> {
        let number = merge.pull.number;
        let pull = pull_request_document(&self.env, repo_root, number)?;
        if !has_state(&pull, "merged") || pull["baseRefName"].as_str() != Some(&merge.base_branch) {
            return Ok(None);
        }
        let Some(mut blockers) = pull_request_blockers_from_json(number, &pull) else {
            return Ok(None);
        };
        if blockers.head_sha != merge.head_sha
            || blockers.pull.head_branch != merge.pull.head_branch
        {
            return Ok(None);
        }
        populate_requires_status_checks(&self.env, repo_root, &pull, &mut blockers);
        Ok(Some(blockers))
    }

    /// Waits up to 120 seconds for in-progress workflows on the head, then
    /// reruns failed jobs. A run on another head is never touched.
    fn rerun_failed_checks(
        &self,
        repo_root: &Path,
        number: u64,
        head_sha: &str,
    ) -> Result<CheckRerunOutcome, OrbitError> {
        rerun::rerun_failed_head_workflows(&self.env, repo_root, number, head_sha)
    }

    fn merge_pull_request(
        &self,
        repo_root: &Path,
        number: u64,
        head_sha: &str,
        message: &MergeMessage,
    ) -> Result<PullRequestMergeOutcome, OrbitError> {
        if !matches!(head_sha.len(), 40 | 64) || !head_sha.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Ok(PullRequestMergeOutcome::NotSent {
                reason: format!("merging pull request #{number} requires its exact head commit"),
            });
        }
        let methods = task_forge_gh_request_as(
            &self.env,
            FORGE_MUTATION_QUOTA_CALLER,
            orbit_tools::github_cli::repository_merge_methods_request(),
            repo_root,
            "gh repo view",
        )
        .and_then(|stdout| orbit_tools::github_cli::parse_gh_json(&stdout, "gh repo view"));
        let methods = match methods {
            Ok(methods) => methods,
            Err(error) => {
                return Ok(PullRequestMergeOutcome::NotSent {
                    reason: error.to_string(),
                });
            }
        };
        let Some(method) = [
            ("squashMergeAllowed", "squash"),
            ("rebaseMergeAllowed", "rebase"),
            ("mergeCommitAllowed", "merge"),
        ]
        .into_iter()
        .find_map(|(field, method)| {
            (methods.get(field).and_then(Value::as_bool) == Some(true)).then_some(method)
        }) else {
            return Ok(PullRequestMergeOutcome::Refused {
                reason: "the repository permits no merge method".to_string(),
            });
        };
        let mut request = orbit_tools::github_cli::merge_pull_request_at_head_request(
            number, head_sha, method, message,
        );
        request.current_dir = Some(repo_root.to_string_lossy().into_owned());
        let result = orbit_tools::github_quota::run_gh_request(
            &self.env,
            FORGE_MUTATION_QUOTA_CALLER,
            &request,
        )?;
        if !result.success {
            // This text is returned to an agent's call.
            let stderr =
                orbit_common::security::redaction::redact_all_and_home(result.stderr.trim());
            if !result.timed_out
                && let Some(reason) = forge_refusal_reason(&stderr)
            {
                return Ok(PullRequestMergeOutcome::Refused { reason });
            }
            return Err(OrbitError::Execution(format!(
                "gh api merge of pull request #{number} failed: {stderr}"
            )));
        }
        let answer = orbit_tools::github_cli::parse_gh_json(&result.stdout, "gh api merge")?;
        match answer.get("sha").and_then(Value::as_str) {
            Some(merge_commit) if answer.get("merged").and_then(Value::as_bool) == Some(true) => {
                Ok(PullRequestMergeOutcome::Merged {
                    merge_commit: merge_commit.to_string(),
                })
            }
            _ => Err(OrbitError::Execution(format!(
                "gh api merge of pull request #{number} did not confirm a merge"
            ))),
        }
    }

    fn update_pull_request_branch(
        &self,
        repo_root: &Path,
        number: u64,
        head_branch: &str,
        base_branch: &str,
        expected_head_sha: &str,
    ) -> Result<PullRequestRefreshOutcome, OrbitError> {
        refresh::update_pull_request_branch_with_gh(
            &self.env,
            repo_root,
            number,
            head_branch,
            base_branch,
            expected_head_sha,
        )
    }

    fn authenticated_login(&self, repo_root: &Path) -> Result<String, OrbitError> {
        let stdout = task_forge_gh_request(
            &self.env,
            orbit_tools::github_cli::authenticated_login_request(),
            repo_root,
            "gh api user",
        )?;
        let login = stdout.trim();
        if login.is_empty() {
            return Err(OrbitError::Execution(
                "gh api user returned no login".to_string(),
            ));
        }
        Ok(login.to_string())
    }

    fn close_pull_request(
        &self,
        repo_root: &Path,
        number: u64,
        comment: &str,
    ) -> Result<(), OrbitError> {
        task_forge_gh_request(
            &self.env,
            orbit_tools::github_cli::close_pull_request_request(number, comment),
            repo_root,
            "gh pr close",
        )
        .map(|_| ())
    }

    #[cfg(any(test, feature = "test-support"))]
    fn with_env(&self, env: &orbit_common::Env) -> Option<Arc<dyn TaskPrForge>> {
        Some(Arc::new(Self {
            env: env.clone(),
            review_deliveries: self.review_deliveries.clone(),
        }))
    }
}

/// The shared review-delivery cache's observation of pull request `number`
/// in `repo_root`, while it is fresh enough to answer a live read.
pub fn fresh_review_delivery(repo_root: &Path, number: u64) -> Option<ReviewDelivery> {
    review_delivery::ReviewDeliveryCache::shared().fresh(repo_root, number)
}

/// Judge `answer`, a `github.pr.delivery` answer a caller read elsewhere (its
/// host broker), from a read that began at `read_started`, and store it in the
/// shared review-delivery cache that [`GhTaskPrForge`] and its cache-only
/// reads share. Returns the observation the cache now holds: a newer read's
/// when one already stored it.
pub fn store_review_delivery_answer(
    repo_root: &Path,
    number: u64,
    read_started: std::time::Instant,
    answer: &Value,
) -> Result<ReviewDelivery, OrbitError> {
    let delivery = review_delivery::delivery_from_answer(number, answer)?;
    Ok(review_delivery::ReviewDeliveryCache::shared().store(
        repo_root,
        number,
        read_started,
        delivery,
    ))
}

/// The forge for a host-bound runtime. This crate's own unit tests never
/// reach a real forge: a done or rejected fixture task must not touch a
/// repository's PRs from whichever checkout the tests run in.
#[must_use]
pub fn default_task_pr_forge(env: &orbit_common::Env) -> Arc<dyn TaskPrForge> {
    if cfg!(test) {
        Arc::new(NoTaskPrForge)
    } else {
        Arc::new(GhTaskPrForge::new(env))
    }
}

pub(super) fn view_pull_request(
    env: &orbit_common::Env,
    repo_root: &Path,
    number: u64,
) -> Result<Value, OrbitError> {
    let stdout = task_forge_gh_request(
        env,
        orbit_tools::github_cli::view_pull_request_request(number),
        repo_root,
        "gh pr view",
    )?;
    orbit_tools::github_cli::parse_gh_json(&stdout, "gh pr view")
}

/// Whether a failed `gh api` call's stderr is the forge's own rejection of the
/// request: an HTTP 4xx, which `gh` reports as `gh: <reason> (HTTP 405)`. A
/// timed-out request or rate limit, a server error and a transport failure
/// leave the outcome unknown or say nothing about the request.
pub(super) fn forge_refused_request(stderr: &str) -> bool {
    stderr
        .rsplit_once("(HTTP ")
        .and_then(|(_, status)| status.split_once(')'))
        .and_then(|(status, _)| status.parse::<u16>().ok())
        .is_some_and(|status| (400..500).contains(&status) && !matches!(status, 408 | 429))
}

/// The reason a forge refusal reports, or `None` when [`forge_refused_request`]
/// does not read `stderr` as one. A credential or permission refusal is typed
/// by `orbit_tools::github_auth::refusal` and says so, naming the permissions
/// Orbit needs.
pub(super) fn forge_refusal_reason(stderr: &str) -> Option<String> {
    use orbit_tools::github_auth::refusal::{GithubRefusal, classify_github_refusal};
    if !forge_refused_request(stderr) {
        return None;
    }
    Some(match classify_github_refusal(stderr) {
        Some(GithubRefusal::Permission) => format!(
            "{}: {stderr}",
            orbit_tools::github_auth::permission::permission_failure_hint()
        ),
        Some(GithubRefusal::Credential) => {
            format!("GitHub refused the host's credential; run `gh auth status`: {stderr}")
        }
        None => stderr.to_string(),
    })
}

fn has_state(entry: &Value, state: &str) -> bool {
    entry
        .get("state")
        .and_then(Value::as_str)
        .is_some_and(|reported| reported.eq_ignore_ascii_case(state))
}

/// Run one forge `gh` request in `repo_root` under the host's GitHub quota
/// guard. A local refusal or GitHub's authenticated rate limit stays typed,
/// so a caller can wait for the reset; nothing runs on a local refusal.
pub(super) fn task_forge_gh_request(
    env: &orbit_common::Env,
    request: ExecRequest,
    repo_root: &Path,
    label: &str,
) -> Result<String, OrbitError> {
    task_forge_gh_request_as(env, FORGE_QUOTA_CALLER, request, repo_root, label)
}

/// [`task_forge_gh_request`] spending as `caller`.
pub(super) fn task_forge_gh_request_as(
    env: &orbit_common::Env,
    caller: orbit_tools::github_quota::GithubCaller,
    mut request: ExecRequest,
    repo_root: &Path,
    label: &str,
) -> Result<String, OrbitError> {
    request.current_dir = Some(repo_root.to_string_lossy().into_owned());
    let result = orbit_tools::github_quota::run_gh_request(env, caller, &request)?;
    orbit_tools::github_cli::check_gh_read_result(&result, label)?;
    Ok(result.stdout)
}

/// An entry missing a number, head branch or author cannot be matched safely,
/// so it is skipped rather than guessed at.
fn pull_request_from_json(entry: &Value) -> Option<ForgePullRequest> {
    Some(ForgePullRequest {
        number: entry.get("number")?.as_u64()?,
        head_branch: entry.get("headRefName")?.as_str()?.to_string(),
        body: entry
            .get("body")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        author: entry.pointer("/author/login")?.as_str()?.to_string(),
    })
}

/// A merged entry also needs the branch it merged into and its merge commit;
/// without them it cannot prove where the task's work landed.
fn merged_pull_request_from_json(entry: &Value) -> Option<MergedPullRequest> {
    if !has_state(entry, "merged") {
        return None;
    }
    let non_empty = |value: Option<&Value>| {
        value
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    };
    let commit = |value: Option<&Value>| non_empty(value).filter(|sha| is_full_commit_id(sha));
    Some(MergedPullRequest {
        pull: pull_request_from_json(entry)?,
        url: non_empty(entry.get("url"))?,
        base_branch: non_empty(entry.get("baseRefName"))?,
        head_sha: commit(entry.get("headRefOid"))?,
        merge_commit: commit(entry.pointer("/mergeCommit/oid"))?,
        merged_at: entry.get("mergedAt")?.as_str()?.parse().ok()?,
    })
}

fn open_pull_request_document(
    env: &orbit_common::Env,
    repo_root: &Path,
    number: u64,
) -> Result<Option<Value>, OrbitError> {
    let pull = pull_request_document(env, repo_root, number)?;
    Ok(has_state(&pull, "open").then_some(pull))
}

fn pull_request_document(
    env: &orbit_common::Env,
    repo_root: &Path,
    number: u64,
) -> Result<Value, OrbitError> {
    let stdout = task_forge_gh_request(
        env,
        orbit_tools::github_cli::pull_request_blockers_request(number),
        repo_root,
        "gh api graphql",
    )?;
    let answer = orbit_tools::github_cli::parse_gh_json(&stdout, "gh api graphql")?;
    let Some(pull) = answer
        .pointer("/data/repository/pullRequest")
        .filter(|pull| !pull.is_null())
        .cloned()
    else {
        return Err(OrbitError::Execution(format!(
            "gh api graphql found no pull request #{number}"
        )));
    };
    Ok(pull)
}

/// Blockers of open pull request `number` with known mergeability, beside
/// the document they were read from. Unknown mergeability is its own answer:
/// callers that merge or defer must not treat it as a conflict, a clean
/// merge, or an unreadable rollup. Check reads use
/// `pull_request_required_checks` instead.
fn known_mergeability_blockers(
    env: &orbit_common::Env,
    repo_root: &Path,
    number: u64,
) -> Result<Option<(Value, PullRequestBlockers)>, OrbitError> {
    let Some(pull) = open_pull_request_document(env, repo_root, number)? else {
        return Ok(None);
    };
    match pull.get("mergeable").and_then(Value::as_str) {
        Some("UNKNOWN") => return Err(OrbitError::PullRequestMergeabilityUnknown { number }),
        Some("MERGEABLE" | "CONFLICTING") => {}
        _ => return Err(unreadable_pull_request_blockers(number)),
    }
    let mut blockers = pull_request_blockers_from_json(number, &pull)
        .ok_or_else(|| unreadable_pull_request_blockers(number))?;
    populate_requires_status_checks(env, repo_root, &pull, &mut blockers);
    Ok(Some((pull, blockers)))
}

fn unreadable_pull_request_blockers(number: u64) -> OrbitError {
    OrbitError::Execution(format!(
        "gh api graphql did not report the author, head, mergeability and complete \
         required checks of pull request #{number}"
    ))
}

/// Read a GraphQL pull request answer's required checks. `conflicting` is
/// true only for `CONFLICTING`; `UNKNOWN` and any other spelling are not a
/// conflict, and a missing mergeability field does not hide the checks. A
/// head the rollup does not describe, or a truncated rollup, cannot be
/// judged, so neither is reported as no blocker; nor is an empty head SHA
/// or an omitted rollup, while an explicit `null` rollup reports no checks.
/// A required context without a usable name or context is kept as
/// `unnamed check`. Every context must say
/// whether it is required: an unreadable flag cannot prove a failed or
/// unfinished check optional.
fn pull_request_blockers_from_json(number: u64, pull: &Value) -> Option<PullRequestBlockers> {
    let rollup = rollup::head_rollup(pull)?;
    let head_sha = rollup.head_sha.to_string();
    let conflicting = pull.get("mergeable").and_then(Value::as_str) == Some("CONFLICTING");
    let mut failed_required_checks = Vec::new();
    let mut pending_required_checks = Vec::new();
    let mut passed_required_checks = Vec::new();
    let mut inconclusive_required_checks = Vec::new();
    for check in rollup.required_checks()? {
        let name = check.name.unwrap_or("unnamed check").to_string();
        match check.state {
            Some(CheckState::Failed) => failed_required_checks.push(name),
            Some(CheckState::Passed) => {
                if check.owed_state != Some(CheckState::Passed) {
                    inconclusive_required_checks.push(name.clone());
                }
                passed_required_checks.push(name);
            }
            Some(CheckState::Pending) | None => pending_required_checks.push(name),
        }
    }
    let requires_status_checks = if !failed_required_checks.is_empty()
        || !pending_required_checks.is_empty()
        || !passed_required_checks.is_empty()
        || classic_branch_protection_requires_checks(pull) == Some(true)
    {
        Some(true)
    } else {
        None
    };
    let mut unreported_required_checks = classic_required_contexts(pull);
    unreported_required_checks.retain(|configured| {
        ![
            &failed_required_checks,
            &pending_required_checks,
            &passed_required_checks,
        ]
        .into_iter()
        .any(|observed| observed.contains(configured))
    });
    Some(PullRequestBlockers {
        pull: ForgePullRequest {
            number,
            head_branch: pull.get("headRefName")?.as_str()?.to_string(),
            body: pull
                .get("body")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            author: pull.pointer("/author/login")?.as_str()?.to_string(),
        },
        head_sha,
        conflicting,
        failed_required_checks,
        pending_required_checks,
        passed_required_checks,
        inconclusive_required_checks,
        unreported_required_checks,
        requires_status_checks,
        policy_read_failure: None,
    })
}

/// The check names classic branch protection requires on the base branch. An
/// entry without a readable name is kept under a placeholder that no check
/// reports, so it can never be taken as satisfied.
fn classic_required_contexts(pull: &Value) -> Vec<String> {
    let Some(checks) = pull
        .pointer("/baseRef/branchProtectionRule/requiredStatusChecks")
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    checks
        .iter()
        .map(|check| {
            check
                .get("context")
                .and_then(Value::as_str)
                .unwrap_or("unnamed required check")
                .to_string()
        })
        .collect()
}

fn classic_branch_protection_requires_checks(pull: &Value) -> Option<bool> {
    let base_ref = pull.get("baseRef").filter(|value| !value.is_null())?;
    let rule = base_ref.get("branchProtectionRule")?;
    if rule.is_null() {
        return Some(false);
    }
    let checks = rule.get("requiredStatusChecks")?.as_array()?;
    Some(!checks.is_empty())
}

fn ruleset_required_contexts(rules: &Value) -> Option<Vec<String>> {
    let rules = rules.as_array().filter(|rules| rules.len() < 100)?;
    let mut configured = Vec::new();
    for rule in rules {
        if rule.get("type")?.as_str()? == "required_status_checks" {
            let checks = rule
                .pointer("/parameters/required_status_checks")?
                .as_array()?;
            for check in checks {
                configured.push(check.get("context")?.as_str()?.to_owned());
            }
        }
    }
    Some(configured)
}

fn populate_requires_status_checks(
    env: &orbit_common::Env,
    repo_root: &Path,
    pull: &Value,
    blockers: &mut PullRequestBlockers,
) {
    // Preserve observed checks, but do not claim a complete policy until both
    // sources have been read successfully.
    let observed_requirement = blockers.requires_status_checks.take();
    // An unreadable classic rule cannot establish whether rulesets add checks.
    // When classic protection is readable, rulesets still layer on top of it,
    // so inspect them whether classic protection requires checks or not.
    if classic_branch_protection_requires_checks(pull).is_none() {
        return;
    }
    let Some(base_branch) = pull
        .get("baseRefName")
        .and_then(Value::as_str)
        .filter(|base| !base.is_empty())
    else {
        return;
    };
    let rules = task_forge_gh_request(
        env,
        orbit_tools::github_cli::branch_protection_rules_request(base_branch),
        repo_root,
        "gh api rules/branches",
    )
    .and_then(|stdout| orbit_tools::github_cli::parse_gh_json(&stdout, "gh api rules/branches"));
    let rules = match rules {
        Ok(rules) => rules,
        Err(error) => {
            blockers.policy_read_failure = Some(error.to_string());
            return;
        }
    };
    let Some(configured) = ruleset_required_contexts(&rules) else {
        return;
    };
    if configured.is_empty() {
        blockers.requires_status_checks = Some(observed_requirement.unwrap_or(false));
        return;
    }
    blockers.requires_status_checks = Some(true);
    for name in configured {
        let reported = [
            &blockers.failed_required_checks,
            &blockers.pending_required_checks,
            &blockers.passed_required_checks,
            &blockers.unreported_required_checks,
        ]
        .into_iter()
        .any(|names| names.contains(&name));
        if !reported {
            blockers.unreported_required_checks.push(name);
        }
    }
}

/// Run lease lifetime maintenance with this runtime's forge.
pub fn sweep_lease_lifetimes(
    runtime: &crate::Host,
    deadline: std::time::Instant,
) -> Result<(), OrbitError> {
    crate::stored::locks::lease::sweep_lease_lifetimes(
        runtime.stored(),
        deadline,
        &|repo, binding| {
            runtime
                .task_pr_forge()
                .lease_pull_request(repo, binding)
                .map(|pull| pull.map(|pull| (pull.merged, pull.base_branch, pull.number)))
        },
    )
}

#[cfg(test)]
mod tests;
