use super::*;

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

/// The repository-qualified identity of one open or merged pull request, as
/// an operator's manual delivery link is checked against it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullRequestIdentity {
    /// Provider PR number.
    pub number: u64,
    /// The forge URL, which identifies the repository as well as the number.
    pub url: String,
    /// Head branch name.
    pub head_branch: String,
    /// The head commit the forge reports now.
    pub head_sha: String,
    /// The branch it targets, or merged into.
    pub base_branch: String,
    /// Whether the forge reports it merged; otherwise it is open.
    pub merged: bool,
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
    /// Structured diagnostic when merged-PR check history could not recover
    /// verified pre-merge passing proof for an inconclusive or incomplete
    /// post-merge rollup. `None` for open-PR reads or when proof was complete.
    pub merged_proof_gap: Option<MergedChecksProofGap>,
    /// The base this answer judged: its branch, tip and complete
    /// required-check policy. `None` when any of them could not be read. A
    /// merge rereads it immediately before it is sent and refuses on any
    /// change.
    pub merge_base: Option<ForgeMergeBase>,
}

/// The base branch, its tip and the required-check gates of its rulesets and
/// classic protection, as one open pull request's blockers read saw them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ForgeMergeBase {
    /// The base branch the pull request targets.
    pub base_branch: String,
    /// The base branch's tip commit.
    pub base_sha: String,
    /// Every required gate of the rulesets and classic protection, sorted.
    pub required_gates: Vec<orbit_types::workflow::RequiredGate>,
}

/// Why merged-PR check verification could not recover pre-merge passing proof,
/// distinguishing genuinely absent pre-merge proof from unproven post-merge
/// activity or incomplete timelines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MergedChecksProofGap {
    /// One or more required checks had no verifiable pre-merge passing proof
    /// for the final head, base, required policy and app identity (for example,
    /// skipped or neutral before merge, unreported, or app-mismatched).
    AbsentPreMergeProof {
        /// Required check names lacking verified pre-merge passing proof.
        missing_or_inconclusive: Vec<String>,
        /// Concise factual cause.
        detail: String,
    },
    /// Pre-merge passing proof existed, but post-merge activity could not be
    /// authenticated as close-only bookkeeping (for example, a substantive
    /// post-merge failure, cancellation, neutral result, actual rerun, or
    /// unprovable event identity).
    PostMergeNoiseUnproven {
        /// Required check names left inconclusive or affected.
        inconclusive: Vec<String>,
        /// Concise factual cause.
        detail: String,
    },
    /// Check or workflow history was truncated, incomplete, or had missing or
    /// ambiguous timestamps, so pre-merge proof could not be verified.
    IncompleteTimeline {
        /// Required check names that could not be verified.
        inconclusive: Vec<String>,
        /// Concise factual cause.
        detail: String,
    },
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

/// One base-branch commit and how its required checks ended there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BaseCommitChecks {
    /// The commit the checks ran on.
    pub sha: String,
    /// `Passed` when every required check succeeded and `Failed` when one
    /// failed. `Pending` when the commit says neither: a check is running,
    /// missing, skipped or cancelled. `None` when its checks cannot be read.
    pub state: Option<orbit_engine::CheckState>,
}

/// One GitHub Actions run of the base branch's CI on a merge commit, for an
/// operator to read. It is no proof: it carries no
/// [`ObservedEvidence`](orbit_types::workflow::ObservedEvidence), so nothing
/// settles a criterion on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BaseCiRun {
    /// The workflow's name, else its file.
    pub workflow: String,
    /// The forge's run ID.
    pub run_id: u64,
    /// The newest attempt, which `result` describes.
    pub attempt: Option<u64>,
    /// What started it: `push` or `workflow_dispatch`.
    pub event: String,
    /// Its conclusion, or its status while it has none.
    pub result: String,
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
    /// The forge refused it because the base branch moved concurrently;
    /// nothing merged, and a later attempt may try again.
    BaseModified {
        /// The forge's own reason.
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

    /// The identity of pull request `number` while it is open or merged, read
    /// on its own. `None` when it is closed without a merge, or when this
    /// forge cannot tell: the default, so a forge without it links nothing.
    fn pull_request_identity(
        &self,
        _repo_root: &Path,
        _number: u64,
    ) -> Result<Option<PullRequestIdentity>, OrbitError> {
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

    /// The base CI runs on exactly `merge_commit` that the workspace's own
    /// repository started by a push to `landing_branch` or by hand. An
    /// incomplete listing is an error. `None` when this forge cannot tell.
    fn base_ci_runs(
        &self,
        _repo_root: &Path,
        _merge_commit: &str,
        _landing_branch: &str,
    ) -> Result<Option<Vec<BaseCiRun>>, OrbitError> {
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

    /// The cached review-delivery observation for pull request `number` while
    /// it is still fresh enough to answer a live read without calling the
    /// forge. `None` when no fresh observation is cached.
    fn fresh_review_delivery(&self, _repo_root: &Path, _number: u64) -> Option<ReviewDelivery> {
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

    /// Observe the branch's newest commits along its first-parent history,
    /// tip first and up to a fixed bound. `None` when this forge cannot tell.
    fn base_branch_history(
        &self,
        _repo_root: &Path,
        _branch: &str,
        _deadline: std::time::Instant,
    ) -> Result<Option<Vec<BaseCommitChecks>>, OrbitError> {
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

    /// Put `label` on pull request `number`, keeping its other labels. A
    /// repeat changes nothing. The default refuses before a request.
    fn add_pull_request_label(
        &self,
        _repo_root: &Path,
        number: u64,
        _label: &str,
    ) -> Result<(), OrbitError> {
        Err(OrbitError::Execution(format!(
            "this forge cannot label pull request #{number}"
        )))
    }

    /// Take `label` off pull request `number`, open or not. A label that is
    /// not there is success. The default refuses before a request.
    fn remove_pull_request_label(
        &self,
        _repo_root: &Path,
        number: u64,
        _label: &str,
    ) -> Result<(), OrbitError> {
        Err(OrbitError::Execution(format!(
            "this forge cannot label pull request #{number}"
        )))
    }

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
