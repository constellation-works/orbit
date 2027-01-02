use chrono::{DateTime, Utc};
use orbit_types::task::{Task, TaskReferenceIndex, TaskStatus};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

use super::shared_base_repair::SharedBaseRepairWait;
use crate::app::automation::FootprintPilots;
use crate::app::run::PublishedResume;
use crate::runtime::stored::locks::TaskLockOverlap;
use crate::unit::admission::executor_order::DispatchOrder;
use crate::unit::admission::unknown_footprint::FootprintWait;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct BacklogTaskExclusion {
    pub(crate) id: String,
    pub(crate) reason: BacklogTaskExclusionReason,
    pub(crate) conflicts: Vec<BacklogTaskConflict>,
    /// The crew the task would have dispatched as, on a
    /// [`BacklogTaskExclusionReason::CrewNotAllowed`],
    /// [`BacklogTaskExclusionReason::CrewEnvUnset`] or
    /// [`BacklogTaskExclusionReason::HumanCrew`] exclusion. Naming the
    /// *effective* crew — not the raw `task.crew`, which is often unset and
    /// inherited — is what makes the exclusion actionable [ORB-11242].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) crew: Option<String>,
    /// What an operator has to change for this task to become admissible, on
    /// an exclusion the drain cannot resolve by itself. A lock conflict clears
    /// when the holder finishes and needs no instruction; an
    /// [`BacklogTaskExclusionReason::InheritedOnlyEpicRoot`] never clears until
    /// the task is edited, so it carries one. A lock conflict whose task
    /// reserves its surface says so here, and the
    /// [`BacklogTaskExclusionReason::SurfaceReserved`] exclusions it causes
    /// name it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) detail: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum BacklogTaskExclusionReason {
    ContextLockConflict,
    /// All eligible automatic crews are excluded by a recorded model refusal
    /// in this host's provider context.
    ProviderModelAccessHold,
    /// The task carries the reserved `no-drain` tag: no automatic drain,
    /// pull-drain follower or automatic admission pass admits it. An
    /// explicit `orbit run ship <id>` still runs it, and removing the tag
    /// makes it eligible on the next pass. Serializes as `no_drain_tag`.
    NoDrainTag,
    /// The task's crew is a human crew (`[crews.<name>] kind = "human"`): the
    /// work waits for that operator. No drain admits it, whatever its
    /// `--allow-crew` list names, and it is never re-crewed onto an agent.
    /// `crew` names the human crew; reassigning the task to an agent crew is
    /// the only thing that clears it.
    HumanCrew,
    /// The task selects a delivery job with a `delivery:<job>` tag that cannot
    /// deliver it in the drain's ship mode — its plugin is disabled or
    /// uninstalled, or the job does not declare that mode. The task stays in
    /// `backlog` rather than failing a gate run on every drain pass; `detail`
    /// carries the refusal, naming the plugin when one is installed.
    DeliveryJobUnavailable,
    /// The drain delivers in PR mode, the task would ship through the PR
    /// pipeline, and no Git remote of the checkout names a network host, so
    /// `pr_open` could never succeed. `detail` names the remotes,
    /// `orbit workspace ship-mode local`, and the `delivery:task_local_pipeline`
    /// tag that delivers just this task locally.
    PrForgeRemoteMissing,
    /// The run window permits a set of crews and this task's effective crew is
    /// not one of them [ORB-11242]. The task is left in `backlog` exactly as
    /// it is — never silently re-crewed — and the remaining eligible work
    /// keeps filling the drain's slots.
    CrewNotAllowed,
    /// Every otherwise permitted candidate has an unset declared env source.
    CrewEnvUnset,
    /// The task's `os:` tags name no OS this host runs. It stays in `backlog`
    /// for a host that does — a follower pulling from this owner, say — and
    /// `detail` names the wait (`waits for a macos host (os:macos)`).
    HostOsMismatch,
    /// The task's `requires_labels` name a capability label this host does
    /// not carry (its `machine.labels` plus its OS). It stays in `backlog`
    /// for a host that does, and `detail` names the wait and the labels this
    /// host lacks. Checked after [`Self::HostOsMismatch`].
    HostLabelsMissing,
    /// The task is tagged `ui` and this host has no verified headless browser
    /// kit to render its change. It stays in `backlog` for a host that has
    /// one — a follower whose request declares a kit, say — and `detail`
    /// names the wait and the install command. Checked after
    /// [`Self::HostOsMismatch`], so a task this host's OS cannot run names
    /// that wait first.
    BrowserKitMissing,
    GroupMemberConflict,
    /// An `epic`-tagged root that declared no `context_files` of its own while
    /// its descendants did. Admission no longer inherits their surface, so the
    /// root would take a slot while reserving nothing — the population is
    /// [`orbit_types::task::inherited_only_epic_roots`]. Only an edit to the
    /// task clears this, so the exclusion carries a `detail`.
    InheritedOnlyEpicRoot,
    /// Automated work must be prepared before an implementation lane can
    /// consume it; urgency does not substitute for a complexity assessment.
    /// Work tagged [`orbit_types::task::NO_DIFF_EXPECTED_TAG`] is exempt — see
    /// [`super::exclusions::clears_complexity_gate`].
    UnassessedComplexity,
    /// A live task-pilot run holds a successful preparation checkpoint for
    /// this task. Delivery waits until that run settles its assessment.
    ActivePilotPreparation,
    /// The latest applied pilot assessment identifies duplicate work. Only a
    /// newer clear assessment or an explicit operator decision releases it.
    PilotDuplicate,
    /// The latest applied pilot assessment could not establish the task's
    /// lock footprint, so its selectors are not verified. Only a newer
    /// assessment with a bounded footprint or an explicit operator decision
    /// releases it.
    PilotFootprintUnresolved,
    /// Description or acceptance criteria changed after the assessment.
    PilotAssessmentStale,
    /// The latest applied pilot assessment identifies work already landed.
    PilotAlreadyLanded,
    /// Current validation needs an operator-reserved governed operation.
    OperatorValidationHandoff,
    /// The latest assessment identifies operator-side work no managed lane can perform.
    HostOperationalHandoff,
    /// The latest applied pilot assessment found a criterion that needs
    /// native evidence from an OS this host does not run, and the task's
    /// `os:` tags do not name that OS. `detail` names the criterion and the
    /// tag to add; the tag, a re-scope, an operator decision or a newer
    /// assessment without the finding clears it. A host of that OS may
    /// still start the task.
    NativeOsRequired,
    /// Effective `review.timing` is `before_pr` and this delivery is the local-only
    /// route. Pipeline admission refuses that combination; the task stays in
    /// `backlog` until the switch is turned off or delivery uses the PR route.
    /// `detail` names the deciding config layer and the remedy [ORB-14168].
    LocalRouteBeforePr,
    /// Effective `review.timing` is `before_landing` and this delivery is the
    /// local-only route, which opens no pull request to review. Pipeline
    /// admission refuses it the same way; `detail` names the deciding config
    /// layer and the remedy [ORB-14849].
    LocalRouteBeforeLanding,
    /// The task's last delivery failed a required command its base fails the
    /// same way, and the base has not moved to a commit that may pass it
    /// [ORB-14258]. The task stays in `backlog`; the hold lifts by itself once
    /// the command passes on a new base tip, and `detail` names the base and
    /// command.
    BaselineRedHold,
    /// The task's last run was refused by an Orbit upgrade, and an upgrade is
    /// still waiting to switch this host's store generation, or its state
    /// cannot be read [ORB-32026]. The task stays in `backlog` with its
    /// candidate kept; the wait lifts by itself once the upgrade settles, and
    /// `detail` names the waiting upgrade.
    UpgradePending,
    /// The task's last local run failed on its provider (capacity, an
    /// unusable provider, or a content-policy refusal), and the hold that
    /// failure placed excludes every crew the task could run as until its
    /// `not_before` [ORB-14266]. A hold that leaves another crew admits the
    /// task on that crew instead. `detail` names the run, the failure, the
    /// excluded crews and the time.
    ProviderBackoff,
    /// The task's `not_before` is still ahead. No dispatcher starts it until
    /// then: the hold lifts by itself on the first admission pass after that
    /// time, with no timer. `detail` names the time. An operator's explicit
    /// ship records a `schedule_overridden` event for that time, which lifts
    /// it early.
    Scheduled,
    /// A conditional final-recovery requeue is waiting.
    FinalRecoveryWait,
    /// Every crew the task may run as belongs to a provider whose latest usage
    /// reading on this host is exhausted, or at or above the configured
    /// threshold, and the reading is still live [ORB-14697]. A crew left
    /// unlimited takes the task instead. The exclusion lifts by itself once
    /// the reading's reset passes; `detail` names the provider, window, used
    /// percent, threshold, reset and the crews skipped.
    ProviderLimit,
    /// A critical or high-priority task ranked ahead of this one waits only on
    /// context locks, and this task's surface overlaps the surface it reserves.
    /// Admitting this task would take a lock the reserving task needs as soon
    /// as it frees, so it waits until the reserving task is admitted or leaves
    /// `backlog`. `conflicts` names the reserving task; reservations are
    /// bounded per pass (see `surface_reservation`).
    SurfaceReserved,
    /// The task declares no footprint and a task pilot on this host will
    /// prepare one; a multi-slot ship waits for it [ORB-15191]. `detail`
    /// names the deadline and the fix.
    AwaitingFootprint,
    /// The task declares no footprint, no pilot will prepare one, and other
    /// work is in flight or ranked ahead, so a multi-slot ship leaves it for a
    /// run where it goes alone [ORB-15191]. `detail` names the fix.
    AwaitingExclusiveSlot,
    /// The task needs the host-wide perf lane and another perf task on this
    /// host holds it: a claim, an in-progress run, or a task an owner wave
    /// admitted that has not started. It waits until that holder leaves the
    /// lane; `detail` names the holder.
    PerfLaneBusy,
    /// A dependency of the task is `done`, but its commits exist only on other
    /// refs than the base this delivery cuts from. Dispatching it would fail
    /// `worktree_setup` on every pass; the task waits in `backlog` and the hold
    /// lifts by itself once the dependency's commits reach the base. `detail`
    /// names the dependency and the commits.
    DependencyNotDelivered,
}

impl BacklogTaskExclusionReason {
    /// The reason code every report carries: the variant's serde name.
    pub(crate) fn code(self) -> String {
        match serde_json::json!(self) {
            serde_json::Value::String(code) => code,
            other => other.to_string(),
        }
    }
}

/// The overlap `orbit task eligible` reports, so a conflict means the same
/// thing to a drain and to an operator choosing work.
pub(crate) type BacklogTaskConflict = TaskLockOverlap;

/// The task population and leaf eligibility result shared by automatic
/// dispatch and its read-only diagnostic.  Keeping the lock filter here
/// prevents the diagnostic from becoming a second scheduler.
pub(crate) struct BacklogSnapshot {
    /// Every open task in the workspace and the closed tasks the snapshot's
    /// tree rules reach — ancestors for the group-conflict roll-up,
    /// descendants of an epic root that declares no context — plus whatever
    /// [`BacklogSnapshot::include_tasks`] added, as envelope metadata (see
    /// `population::admission_population`): the body documents
    /// (`description`, `acceptance_criteria`, `plan`, `execution_summary`) are
    /// empty, and nothing in admission, exclusion or readiness reads them.
    /// This is the one materialized copy; the other fields refer into it by ID
    /// rather than holding clones.
    pub(crate) task_lookup: BTreeMap<String, Task>,
    /// The registry-global status projection. Deliberately not derived from
    /// `task_lookup`: task lists are workspace-scoped, dependency readiness
    /// is not, and a dependency on a task in another workspace resolves only
    /// here. Backlog tasks' archived dependencies that reached `done` first
    /// project as `done` (`app::task::dependency_status_index`).
    pub(crate) status_by_id: BTreeMap<String, TaskStatus>,
    pub(crate) reference_index: TaskReferenceIndex,
    /// Admissible leaf task IDs in dispatch order; the tasks are in
    /// `task_lookup`.
    pub(crate) admissible_leaves: Vec<String>,
    pub(crate) excluded: Vec<BacklogTaskExclusion>,
    /// Selector -> the `in-progress` / `review` tasks holding it. Carried on
    /// the snapshot rather than recomputed by each consumer so admission
    /// selection, exclusion reasons, and the lock-wait diagnostic all name the
    /// same holder for the same selector [ORB-11973].
    pub(crate) lock_holders: BTreeMap<String, Vec<String>>,
    /// Tasks with live execution claims on a different machine.
    pub(crate) remote_claims: BTreeSet<String>,
    /// Backlog tasks minted over a frozen delivery batch that nears its
    /// admission deadline, with that deadline [ORB-14624]. They sort ahead of
    /// same-priority backlog in `admissible_leaves`.
    pub(crate) expiring_batches: BTreeMap<String, DateTime<Utc>>,
    /// The owner-local dispatch order `admissible_leaves` follows, so
    /// readiness sorts its preview the same way [ORB-17304].
    pub(crate) dispatch_order: DispatchOrder,
    /// The preparation routine definitions read for this pass.
    pub(crate) footprint_pilots: FootprintPilots,
    /// The admissible leaves that declare no footprint, and what each waits
    /// for in a multi-slot run [ORB-15191]. The snapshot does not know the
    /// run's slots, so the wave applies them, not this filter.
    pub(crate) footprint_waits: BTreeMap<String, FootprintWait>,
    /// The admissible leaves whose next run resumes a publication a
    /// final-recovery requeue preserved (`crate::app::run::published_resume`).
    /// They adopt their existing branch and pull request without editing the
    /// working tree, so no context lock holds them back and none of their
    /// own selectors are reserved at admission; an agent edit they make
    /// later takes the footprint locks first.
    pub(crate) published_resumes: BTreeMap<String, PublishedResume>,
    /// Lock-conflict exclusions that are a proven circular wait between a
    /// CI-failure sweep repair and a red PR task holding a selector its
    /// recovery added, by repair task [ORB-25510]. Their exclusions' `detail`
    /// already says so; readiness also reports the structured evidence.
    pub(crate) shared_base_waits: BTreeMap<String, SharedBaseRepairWait>,
}
