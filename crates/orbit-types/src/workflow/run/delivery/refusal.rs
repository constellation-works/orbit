//! Fail-closed delivery decisions that hold a run rather than fail it.

use serde::{Deserialize, Serialize};

/// Why a delivery step was left held, when its refusal does not say enough.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HeldStepCause {
    /// Auto-fix stopped before another repair could be admitted.
    AutoFixStopped,
    /// Recovery ran but did not repair the failing head.
    UnrepairedCheckRepair,
    /// The local quota guard refused `pr_open`'s pull request lookup. Carries
    /// the reset and the delivery's tasks to run finalization. Never stored: a
    /// binary that predates it could not read the step back.
    #[serde(skip)]
    PrOpenGraphqlQuota {
        /// When `graphql` reads may resume, in Unix seconds.
        reset_epoch_seconds: u64,
        /// The tasks `pr_open` admitted as its delivery, which need not be the
        /// tasks the job's input names.
        delivery_task_ids: Vec<String>,
    },
    /// Completion held on a local quota refusal with a known reset (such as
    /// `gh pr view` hitting the exhausted `graphql` guard or a throttled base
    /// read without a local `core` hold). Carries that distinction to the job
    /// executor so source-repair guidance mentions the reset only when one
    /// exists. Never stored.
    #[serde(skip)]
    CompletionQuotaObservation,
    /// A merge waits because its delivery, or a task it carries, could not be
    /// read. It shares [`DeliveryRefusal::TaskHeld`] with a real hold, and
    /// this tells the two apart. Never stored.
    #[serde(skip)]
    DeliveryUnread,
}

/// A deliberate delivery refusal that parks a run. Only the raising boundary
/// assigns these values; diagnostic text alone never establishes a hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryRefusal {
    /// The forge reports a head different from the candidate this run published.
    HeadChanged,
    /// Delivery evidence is missing, contradictory, or cannot be confirmed.
    EvidenceStale,
    /// The blocked head already has a dispatched repair.
    RepairDispatched,
    /// The pull request is still a draft.
    PullRequestDraft,
    /// The pull request closed without merging.
    PullRequestClosed,
    /// The task's current status does not permit promotion.
    TaskNotPromotable,
    /// Owner landing requires a freshly validated conflict repair.
    LandingConflict,
    /// Completion found the pull request's branch in merge conflict and no
    /// authorized repair is admitted: the run has no recovery checkpoint, or
    /// its one conflict refresh already ran. The task stays in review.
    CompletionConflict,
    /// A `completion.hold` rule matched the accepted candidate during an owner
    /// landing under `workflow.distributed_completion = "done"`. The landing
    /// stopped unmerged with the hold recorded, leaving the task in review for
    /// a person to approve.
    CompletionHeld,
    /// A delivered task carried a hold directly before the merge. Nothing was
    /// merged; the task stays in review until someone releases the hold.
    TaskHeld,
    /// Required reviews or checks remain unsatisfied, without a red check.
    RequirementsUnsatisfied,
    /// Failed checks require the base's own result before candidate recovery.
    BaseChecksPending,
    /// Owner landing spent its budget observing a reserved candidate CI rerun.
    CandidateRerunPending,
    /// The completion deadline expired while the last observed PR state was
    /// unmerged. The task stays in review; the PR may have merged since, through
    /// auto-merge or another actor, so the forge is authoritative.
    CompletionBudgetExpired,
    /// GitHub already has a merge in flight. Landing took its allowed
    /// read-only observations and did not see the pinned head merged. The run
    /// holds and does not send another merge.
    MergeInProgress,
    /// The local GitHub quota guard refused a merge or auto-merge before dispatch.
    MergeQuotaUnsent,
    /// Completion followed a moving base as many times as one run permits, or
    /// the base advanced after green-base diagnosis during auto-fix refresh.
    /// Keep its certified recovery and resume on the next authorized owner
    /// drain pass, with a fresh per-run chase budget.
    BaseChaseExhausted,
    /// An auto-fix stop whose check evidence could not be read conclusively.
    CheckEvidenceInconclusive,
    /// An auto-fix stop whose failed-job log shows the runner or the network
    /// failed, not the candidate. No code repair is admitted. The pull request
    /// stays open, and a later auto-fix pass rereads the job.
    RunnerOrNetwork,
    /// Completion's read-only forge observations kept failing with a transport
    /// error before any completion mutation, past the bounded completion
    /// retry. Nothing changed on the forge; the task stays in review and the
    /// held run resumes its completion once the forge answers.
    ForgeObservationUnavailable,
    /// The origin could not be reached while backlog tasks were being admitted
    /// through `worktree_setup`. They remain in backlog for a later admission
    /// after transport recovers. A task already in progress follows ordinary
    /// run failure handling, or claim settlement for a claimed leaf, instead.
    OriginUnavailable,
    /// `worktree_setup` found a `done` dependency whose commits exist only on
    /// other refs, not in the base the run is cut from, while every task being
    /// admitted was still in backlog. They remain there; admission admits them
    /// once the dependency's commits reach the base. A task already in
    /// progress follows ordinary run failure handling instead.
    DependencyNotDelivered,
    /// An in-budget `--auto-fix` check repair was admitted, and the job has
    /// no `step_failure_recovery` to run it. The run holds; the repair stays
    /// uncommitted. Spending the repair budget is still a failure.
    CheckRepairActivityAbsent,
    /// The forge started no run of any required check on the head Orbit
    /// pushed, and the one re-trigger completion requested for that head
    /// produced none either. The task stays in review; no repair is spent.
    CheckRunsAbsent,
    /// A required check failed because of the candidate. The claim ends and
    /// the task returns to the backlog with the candidate kept, or blocks
    /// once the landing repair budget is spent. The held run is not resumed.
    LandingRepairRequeue,
    /// Review admission exhausted the candidate's review or minutes budget.
    /// The operator must renew the ledger or start a fresh delivery attempt.
    ReviewBudgetExhausted,
    /// `candidate_resume` refused a published candidate that an operator must
    /// either repair explicitly or discard. The refusal message is unchanged.
    /// A pushed head that is not the reviewed publication head is held here
    /// [ORB-29909]; other integrity and authority refusals stay failures.
    SourceRepairDecision,
    /// `worktree_setup` found an existing branch or registered checkout whose
    /// tip does not match the freshly resolved base. Setup leaves the branch
    /// and checkout untouched for operator inspection.
    StaleBranch,
    /// A claimed no-diff task produced a candidate requiring operator correction.
    NoDiffExpectedChanged,
    /// A `verify-mock-ui` delivery's capture was not established. Visual
    /// review was removed [ORB-22807]: nothing raises this any more, and it
    /// stays so runs recorded before then still read their refusal.
    VisualNotEstablished,
    /// A live visual review left a finding unresolved. Retired with visual
    /// review [ORB-22807], like [`Self::VisualNotEstablished`].
    VisualReviewUnresolved,
}

impl DeliveryRefusal {
    /// Read a recorded diagnostic code, never a diagnostic message or prefix.
    #[must_use]
    pub fn from_error_code(code: &str) -> Option<Self> {
        match code {
            "delivery_head_changed" => Some(Self::HeadChanged),
            "delivery_evidence_stale" => Some(Self::EvidenceStale),
            "delivery_repair_dispatched" => Some(Self::RepairDispatched),
            "delivery_pr_draft" => Some(Self::PullRequestDraft),
            "delivery_pr_closed" => Some(Self::PullRequestClosed),
            "delivery_task_not_promotable" => Some(Self::TaskNotPromotable),
            "delivery_landing_conflict" => Some(Self::LandingConflict),
            "delivery_completion_conflict" => Some(Self::CompletionConflict),
            "delivery_completion_held" => Some(Self::CompletionHeld),
            "delivery_task_held" => Some(Self::TaskHeld),
            "delivery_requirements_unsatisfied" => Some(Self::RequirementsUnsatisfied),
            "delivery_base_checks_pending" => Some(Self::BaseChecksPending),
            "delivery_candidate_rerun_pending" => Some(Self::CandidateRerunPending),
            "delivery_completion_budget_expired" => Some(Self::CompletionBudgetExpired),
            "delivery_merge_in_progress" => Some(Self::MergeInProgress),
            "delivery_merge_quota_unsent" => Some(Self::MergeQuotaUnsent),
            "base_chase_exhausted" => Some(Self::BaseChaseExhausted),
            "delivery_check_evidence_inconclusive" => Some(Self::CheckEvidenceInconclusive),
            "delivery_runner_or_network" => Some(Self::RunnerOrNetwork),
            "delivery_forge_observation_unavailable" => Some(Self::ForgeObservationUnavailable),
            "delivery_origin_unavailable" => Some(Self::OriginUnavailable),
            "delivery_dependency_not_delivered" => Some(Self::DependencyNotDelivered),
            "delivery_visual_not_established" => Some(Self::VisualNotEstablished),
            "delivery_visual_review_unresolved" => Some(Self::VisualReviewUnresolved),
            "delivery_check_repair_activity_absent" => Some(Self::CheckRepairActivityAbsent),
            "delivery_check_runs_absent" => Some(Self::CheckRunsAbsent),
            "delivery_landing_repair_requeue" => Some(Self::LandingRepairRequeue),
            "review_budget_exhausted" => Some(Self::ReviewBudgetExhausted),
            "delivery_source_repair_decision" => Some(Self::SourceRepairDecision),
            "delivery_stale_branch" => Some(Self::StaleBranch),
            "no_diff_expected_changed" => Some(Self::NoDiffExpectedChanged),
            _ => None,
        }
    }

    /// Whether a claimed leaf holds its task for operator correction without suppressing its host.
    #[must_use]
    pub const fn is_claimed_candidate_hold(self) -> bool {
        matches!(self, Self::StaleBranch | Self::NoDiffExpectedChanged)
    }

    /// The stable diagnostic code of this refusal.
    #[must_use]
    pub const fn error_code(self) -> &'static str {
        match self {
            Self::HeadChanged => "delivery_head_changed",
            Self::EvidenceStale => "delivery_evidence_stale",
            Self::RepairDispatched => "delivery_repair_dispatched",
            Self::PullRequestDraft => "delivery_pr_draft",
            Self::PullRequestClosed => "delivery_pr_closed",
            Self::TaskNotPromotable => "delivery_task_not_promotable",
            Self::LandingConflict => "delivery_landing_conflict",
            Self::CompletionConflict => "delivery_completion_conflict",
            Self::CompletionHeld => "delivery_completion_held",
            Self::TaskHeld => "delivery_task_held",
            Self::RequirementsUnsatisfied => "delivery_requirements_unsatisfied",
            Self::BaseChecksPending => "delivery_base_checks_pending",
            Self::CandidateRerunPending => "delivery_candidate_rerun_pending",
            Self::CompletionBudgetExpired => "delivery_completion_budget_expired",
            Self::MergeInProgress => "delivery_merge_in_progress",
            Self::MergeQuotaUnsent => "delivery_merge_quota_unsent",
            Self::BaseChaseExhausted => "base_chase_exhausted",
            Self::CheckEvidenceInconclusive => "delivery_check_evidence_inconclusive",
            Self::RunnerOrNetwork => "delivery_runner_or_network",
            Self::ForgeObservationUnavailable => "delivery_forge_observation_unavailable",
            Self::OriginUnavailable => "delivery_origin_unavailable",
            Self::DependencyNotDelivered => "delivery_dependency_not_delivered",
            Self::VisualNotEstablished => "delivery_visual_not_established",
            Self::VisualReviewUnresolved => "delivery_visual_review_unresolved",
            Self::CheckRepairActivityAbsent => "delivery_check_repair_activity_absent",
            Self::CheckRunsAbsent => "delivery_check_runs_absent",
            Self::LandingRepairRequeue => "delivery_landing_repair_requeue",
            Self::ReviewBudgetExhausted => "review_budget_exhausted",
            Self::SourceRepairDecision => "delivery_source_repair_decision",
            Self::StaleBranch => "delivery_stale_branch",
            Self::NoDiffExpectedChanged => "no_diff_expected_changed",
        }
    }

    /// The operator's next step for this refusal, as the delivery-refusal
    /// reference states it. `run_id` fills the command for completion holds
    /// that resume the held run.
    #[must_use]
    pub fn operator_next_step(self, run_id: &str) -> String {
        match self {
            Self::HeadChanged => {
                "Compare the pull-request head against the published candidate, then start a new delivery attempt on the current head.".into()
            }
            Self::EvidenceStale => {
                "Re-establish the pinned identity and confirm the merge evidence, then start a new delivery attempt.".into()
            }
            Self::RepairDispatched => {
                "If a repair is running, let it finish. Once the prior run ends, inspect the hold reason and any recovery attempt. If the no-edit repair's unchanged-head rerun is spent and checks still fail, repair and publish a new head before starting a new delivery attempt. If check recovery was absent or unsuccessful and the no-edit rerun is not spent, configure step_failure_recovery if missing; a new authorized delivery run can use remaining per-PR repair budget on the same head, or you can repair and publish a new head.".into()
            }
            Self::PullRequestDraft => {
                "Mark the pull request ready for review, then start a new delivery attempt.".into()
            }
            Self::PullRequestClosed => {
                "Reopen the pull request or open a new one, then start a new delivery attempt.".into()
            }
            Self::TaskNotPromotable => {
                "Move the task to a promotable status, then start a new delivery attempt.".into()
            }
            Self::LandingConflict => {
                "Repair the conflict, revalidate, and hand off again.".into()
            }
            Self::CompletionConflict => {
                concat!(
                    "Repair the conflict on the pull request's branch, or rebase it onto its ",
                    "base and push, then start a new delivery attempt. The task stays in review."
                )
                .into()
            }
            Self::CompletionHeld => concat!(
                "Review the held candidate, then merge the pull request or land the local ",
                "candidate. The handed-off claim is still open, so the task cannot be approved. ",
                "After a merge, run `orbit task settle-merged <task-id>` on the owner. For a ",
                "local candidate, or if that refuses, run `orbit task recover-claim <claim-id> ",
                "--phase handed_off --status done --reason <reason> --request <key>`; the claim ",
                "ID is in the task's pulled_by history entry. Retrying the landing re-evaluates ",
                "completion.hold and holds again until the candidate or rules change. Do not ",
                "resume this held run."
            )
            .into(),
            Self::TaskHeld => concat!(
                "Restore task access if the read failed. If a hold remains, release it when due. ",
                "Under a claim only the operator can do this on the owner with ",
                "`orbit task update <task-id> --release-hold` alone. The owner rechecks an ",
                "authorized single-task pull request or handoff. A task hold costs no retry ",
                "and the next eligible sweep can retry the handoff without backoff even ",
                "after ordinary retries run out, subject to the base-update reservation. ",
                "Any other delivery is finished ",
                "by a person: for several tasks in one pull request, review and merge it, ",
                "fetch the base, then run `orbit task update <task-id> --approve` for each task. For a local ",
                "delivery, review and merge the run's branch into the base, move the task to ",
                "`review` and approve it the same way."
            )
            .into(),
            Self::RequirementsUnsatisfied => {
                concat!(
                    "Satisfy the named gate. A stopped authorized owner landing with typed ",
                    "waiting_gate evidence resumes automatically after a fresh observation ",
                    "confirms the gate cleared, for at most three retries with ",
                    "60/120/240-second minimum backoffs; explicit retries count toward that ",
                    "ceiling. Use Try landing again or orbit task retry-handoff for other ",
                    "stops and after the automatic retry budget is exhausted. Other deliveries ",
                    "need a new attempt."
                )
                .into()
            }
            Self::BaseChecksPending => {
                "Wait for the base's own check result; do not run candidate recovery first.".into()
            }
            Self::CandidateRerunPending => concat!(
                "Check the rerun on GitHub. The owner retries landing automatically within its ",
                "retry budget once the pull request is mergeable and its required and owner-owed ",
                "checks pass."
            )
            .into(),
            Self::CompletionBudgetExpired => {
                "Check the forge for the current pull-request state, then start a new delivery attempt.".into()
            }
            Self::MergeInProgress => concat!(
                "Check the pull request on the forge. If it has merged, retry landing ",
                "so that merged evidence can complete the handoff. Do not send another ",
                "merge while the forge still reports one in progress."
            )
            .into(),
            Self::MergeQuotaUnsent => format!(
                "After GitHub quota resets and capacity is available, run `orbit job resume {run_id}` to recheck the pull request and its gates."
            ),
            Self::BaseChaseExhausted => {
                "Resume on the next authorized owner drain pass. This run keeps its certified recovery and a fresh per-run chase budget.".into()
            }
            Self::CheckEvidenceInconclusive => {
                "Let the next auto-fix pass reread the pull-request status; do not dispatch a repair on that evidence.".into()
            }
            Self::RunnerOrNetwork => concat!(
                "Let the next auto-fix pass reread the failed job; do not dispatch a code repair. ",
                "The runner or the network failed, not the candidate."
            )
            .into(),
            Self::ForgeObservationUnavailable => format!(
                "Run `orbit job resume {run_id}`: it reads the forge again and continues completion from its checkpoints."
            ),
            Self::OriginUnavailable => {
                "Wait for the origin to recover; a later normal admission retries the work. A task already in progress follows ordinary run failure handling instead.".into()
            }
            Self::DependencyNotDelivered => {
                concat!(
                    "Merge or land the dependency's pull request into the base; a later normal ",
                    "admission then runs the task. Use `--ignore-dependency-delivery` only when ",
                    "the dependency's work reached the base under another commit message. A task ",
                    "already in progress follows ordinary run failure handling instead."
                )
                .into()
            }
            Self::CheckRepairActivityAbsent => {
                "Configure step_failure_recovery and start a new authorized delivery run on the same head to admit another repair attempt while per-PR budget remains (this held run is terminal), or repair and publish a new head, then start a new delivery attempt. Exhausting the per-PR budget fails the run.".into()
            }
            Self::CheckRunsAbsent => {
                "An auto-fix pass hands this task back to completion once the head reports a required check run. If none appear, confirm the forge runs workflows for this repository, then start the required checks on that head by hand or push a new head.".into()
            }
            Self::LandingRepairRequeue => {
                "The claim ended and the task returned to the backlog with this candidate kept (or it is blocked once the landing repair budget is spent). The next run repairs that candidate. Do not resume this held run.".into()
            }
            Self::ReviewBudgetExhausted => {
                "Follow the refusal's recovery command: record an operator review-reset before resuming a local run, or requeue a claimed task on its owner for a fresh claim.".into()
            }
            Self::SourceRepairDecision => {
                "Inspect explicit source repair for the publishing run, or discard the candidate (orbit task update <task-id> --status backlog --discard-candidate) so the next run implements fresh. The task is unchanged; do not resume this held run.".into()
            }
            Self::StaleBranch => {
                "For a retained branch or worktree, inspect it, then move the branch aside or delete it only after confirming no retained work is needed. For an owner base that a checkout holds, preserve that checkout's tracked changes and unpushed commits, reconcile it with origin, and do not delete it. For a diverged owner base that no checkout holds, keep its commits and reconcile the branch itself: check it out in a temporary worktree (`git worktree add <dir> <branch>`), merge origin/<base> into it, then remove that worktree; do not delete the branch. Then start a new delivery attempt. Retrying without that recovery will refuse again.".into()
            }
            Self::NoDiffExpectedChanged => {
                concat!(
                    "Inspect the retained candidate. Revert its changes or remove the ",
                    "no-diff-expected tag and resume delivery."
                ).into()
            }
            Self::VisualNotEstablished | Self::VisualReviewUnresolved => {
                "Inspect the held run. This refusal is no longer raised.".into()
            }
        }
    }
}

/// A GitHub quota reset as RFC 3339, or the raw epoch seconds when out of range.
#[must_use]
pub fn github_quota_reset_text(reset_epoch_seconds: u64) -> String {
    i64::try_from(reset_epoch_seconds)
        .ok()
        .and_then(|seconds| chrono::DateTime::from_timestamp(seconds, 0))
        .map_or_else(|| reset_epoch_seconds.to_string(), |time| time.to_rfc3339())
}

/// What an operator does about an explicit source repair that GitHub quota
/// held at `pr_open`. Its authority covers one attempt, so neither the clock
/// nor `orbit job resume` continues it.
#[must_use]
pub fn pr_open_quota_source_repair_guidance(run_id: &str) -> String {
    format!(
        "the clock does not resume this run and `orbit job resume {run_id}` is refused, because \
         operator source-repair authority covers one attempt only; after the reset, either review \
         and merge the pull request and run `orbit task settle-merged <task-id>`, or start over \
         with `orbit task requeue <task-id> --discard-candidate --reason '<why>'`"
    )
}
