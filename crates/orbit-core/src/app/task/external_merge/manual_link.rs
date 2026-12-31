//! A link from a task to a pull request opened by hand.
//!
//! Orbit settles a task from a merged pull request only when it can prove the
//! pull request is the task's delivery. A pull request opened by hand carries
//! none of Orbit's proofs: no publication, no delivery identity, often no
//! `orbit/<TASK-ID>-…` branch. The operator supplies the proof instead, as
//! part of the ordinary handoff write: the task update names the pull request
//! and the exact head delivered.
//!
//! Writing the link is the governed `orbit.task.link_delivery` operation. The
//! tool chokepoint and the update handler admit only a caller holding
//! operator capability: the operator's own command, or a session the
//! operator served with operator authority, which is how a captain links the
//! delivery it hands off. A managed run and automation hold no such
//! capability, and no label or text confers it. One setting widens who may
//! write: with `machine.delivery.agent_link` on, an identified agent session
//! links too, and its link is held to more at settlement
//! ([`session_link`](super::session_link)).
//!
//! The link is one [`MANUAL_DELIVERY_LINKED_EVENT`] history entry whose note
//! is a [`ManualDeliveryLink`]. It binds the workspace, repository, pull
//! request, head and base, the run the task was bound to (or that it had
//! none) and how its writer was admitted; the entry itself names
//! the writer. A task mention, a URL, a branch name or any other free text
//! links nothing. The link gives no authority to merge and is no review:
//! settlement only follows a merge the forge reports, after it matches every
//! bound field, the required checks of that head pass, and any review the
//! workspace or the task requires covers exactly that head. The base is
//! never stated: a link binds only a pull request into the task's own
//! delivery branch.

use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_common::governance::authorization::CallerProvenance;
use orbit_types::identity::{RecordActor, RecordActorKind, agent_from_model, all_agent_families};
use orbit_types::plugin::is_sha1_commit_id;
use orbit_types::task::{
    GITHUB_PR_EXTERNAL_REF_SYSTEM, Task, TaskHistoryEntry, TaskStatus,
    is_human_attributed_task_actor,
};
use serde::{Deserialize, Serialize};

use super::candidate::{DeliveryLanding, delivery_target_branch};
use super::refusal::{MergeSettlementRefusal, MergeSettlementRefusalCode, SweepMergeError};
use super::session_link::{self, SessionLink};
use crate::app::port::{TaskJob, TaskWorkspaceAuto};
use crate::app::task::{self, TaskPublicationPort, TaskUpdateParams, TaskWorkspaceAutoPort};
use crate::runtime::Run;
use crate::runtime::task_pr_forge::{MergedPullRequest, PullRequestIdentity};

/// History event of an operator's manual delivery link. Its note is a
/// [`ManualDeliveryLink`].
pub(super) const MANUAL_DELIVERY_LINKED_EVENT: &str = "manual_delivery_linked";

/// The statuses a manual delivery may be linked in: the ones a hand-delivered
/// task waits in for its merge.
pub(crate) const LINKABLE_STATUSES: [TaskStatus; 3] = [
    TaskStatus::Blocked,
    TaskStatus::InProgress,
    TaskStatus::Review,
];

/// How the writer of a link held operator capability when the update handler
/// admitted it. It records the admission; it is never read from input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ManualLinkAuthority {
    /// A person's own command at an interactive terminal.
    InteractiveTerminal,
    /// A person's own command under the recorded operator override.
    OperatorOverride,
    /// A session the operator served with operator authority.
    OperatorSession,
    /// An identified agent session this host's
    /// `machine.delivery.agent_link` setting admits.
    AgentSession,
}

impl ManualLinkAuthority {
    fn summary(self) -> &'static str {
        match self {
            Self::InteractiveTerminal => "at an interactive terminal",
            Self::OperatorOverride => "under the operator override",
            Self::OperatorSession => "in an operator session",
            Self::AgentSession => "in an agent session the host setting admits",
        }
    }

    /// Whether a writer labelled `by` and recorded as `actor` can have held
    /// this authority. A person's own command writes as that person. An
    /// operator session writes as whoever it serves: a person, or the agent
    /// it names. An agent session writes only as the agent and model it
    /// reported. Orbit's own writers, automation and a caller the write
    /// boundary could not identify never link. Linking and settlement both
    /// decide by this, so no link is recorded that settlement would not read.
    fn fits_writer(self, by: &str, actor: Option<&RecordActor>) -> bool {
        let by = by.trim();
        let agent = names_an_agent(by);
        if self == Self::AgentSession {
            return agent
                && actor.is_some_and(|actor| {
                    actor.actor_kind == RecordActorKind::AgentSession
                        && actor.provider.is_some()
                        && actor.model.is_some()
                });
        }
        let session = self == Self::OperatorSession;
        let labelled = is_human_attributed_task_actor(by) || (session && agent);
        labelled
            && actor.is_none_or(|actor| match actor.actor_kind {
                RecordActorKind::Human => true,
                RecordActorKind::AgentSession => session,
                RecordActorKind::JobRun | RecordActorKind::Routine | RecordActorKind::Unknown => {
                    false
                }
            })
    }
}

/// What an admitted caller states when linking: the pull request, the exact
/// head delivered and, when there is one, where the reading of it stands. The
/// base is never stated: it is the task's own delivery branch. Only the
/// update handler builds one, after it admits the caller to the governed link
/// operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManualDeliveryBind {
    pull_request: u64,
    head_sha: String,
    authority: ManualLinkAuthority,
    reading: Option<String>,
    caller_machine_id: Option<String>,
}

impl ManualDeliveryBind {
    /// The link a caller admitted to the governed link operation states.
    /// `provenance` is how that admission identified the caller as an
    /// operator; any other provenance holds no operator capability.
    pub(crate) fn admitted(
        pull_request: u64,
        head_sha: String,
        provenance: CallerProvenance,
    ) -> Result<Self, OrbitError> {
        let authority = match provenance {
            CallerProvenance::Session => ManualLinkAuthority::OperatorSession,
            CallerProvenance::InteractiveTerminal => ManualLinkAuthority::InteractiveTerminal,
            CallerProvenance::OperatorOverride => ManualLinkAuthority::OperatorOverride,
            CallerProvenance::AgentEnvelope
            | CallerProvenance::LocalCli
            | CallerProvenance::Unknown => {
                return Err(OrbitError::CapabilityDenied(format!(
                    "a caller identified as {provenance} holds no operator capability and \
                     cannot link a manually opened pull request"
                )));
            }
        };
        Ok(Self {
            pull_request,
            head_sha,
            authority,
            reading: None,
            caller_machine_id: None,
        })
    }

    /// The link an agent session states, once the host setting admitted it.
    /// `caller_machine_id` names the machine a remote session called from.
    pub(crate) fn agent_session(
        pull_request: u64,
        head_sha: String,
        caller_machine_id: Option<String>,
    ) -> Self {
        Self {
            pull_request,
            head_sha,
            authority: ManualLinkAuthority::AgentSession,
            reading: None,
            caller_machine_id,
        }
    }

    /// Name where the reading of the delivery stands: a comment or a report
    /// on the task. Orbit records it and verifies nothing about it.
    pub(crate) fn with_reading(mut self, reading: Option<String>) -> Self {
        self.reading = reading;
        self
    }
}

/// Whether the linked task was bound to a run when the operator linked it.
/// A later run binding makes the link stale: that run owns the delivery.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum ManualDeliveryLineage {
    /// The task had no run: the work was done and reviewed by hand.
    NoRun,
    /// The task's stopped run, which published no pull request.
    Run {
        /// The run the task was bound to.
        run_id: String,
    },
}

/// The link a later one replaced, kept so the change is audited.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SupersededManualDelivery {
    /// The pull request the earlier link named.
    pub(super) pull_request: u64,
    /// The head the earlier link named.
    pub(super) head_sha: String,
}

/// An operator's audited association of a task with a manually opened pull
/// request. Stored as the JSON note of [`MANUAL_DELIVERY_LINKED_EVENT`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ManualDeliveryLink {
    /// The workspace the task and link belong to.
    pub(super) workspace_id: String,
    /// The forge repository, as `owner/name`.
    pub(super) repository: String,
    /// The pull request's forge URL.
    pub(super) url: String,
    /// The pull request number.
    pub(super) pull_request: u64,
    /// The exact delivered head commit.
    pub(super) head_sha: String,
    /// The pull request's head branch.
    pub(super) head_branch: String,
    /// The branch the pull request targets.
    pub(super) base_branch: String,
    /// The run the task was bound to, or that it had none.
    pub(super) lineage: ManualDeliveryLineage,
    /// The task's specification digest when it was linked.
    pub(super) task_spec_digest: String,
    /// How the writer was admitted to write the link.
    pub(super) authority: ManualLinkAuthority,
    /// Where the writer said the reading of the delivery stands.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) reading: Option<String>,
    /// What only an agent session's link records.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) session: Option<SessionLink>,
    /// The link this one replaced.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) supersedes: Option<SupersededManualDelivery>,
}

impl ManualDeliveryLink {
    /// Whether the operator wrote it, and not an agent session.
    pub(super) fn is_operators(&self) -> bool {
        self.authority != ManualLinkAuthority::AgentSession && self.session.is_none()
    }

    /// Whether `other` binds the same delivery, whatever either replaced.
    fn same_delivery(&self, other: &Self) -> bool {
        let unlinked = |link: &Self| Self {
            supersedes: None,
            ..link.clone()
        };
        unlinked(self) == unlinked(other)
    }

    fn lineage_summary(&self) -> String {
        match &self.lineage {
            ManualDeliveryLineage::NoRun => "no Orbit run".to_string(),
            ManualDeliveryLineage::Run { run_id } => {
                format!("after run {run_id} published no pull request")
            }
        }
    }
}

/// A task's newest operator link, with who recorded it and when.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct LinkedManualDelivery {
    pub(super) link: ManualDeliveryLink,
    pub(super) by: String,
    pub(super) at: DateTime<Utc>,
    /// Whether the operator made it in their own name, so that it approves
    /// the head against a `completion.hold` rule.
    pub(super) by_the_operator: bool,
}

impl LinkedManualDelivery {
    /// The clause a settlement's landing note adds for this link.
    pub(super) fn landing_clause(&self) -> String {
        format!(
            " (manual delivery linked by {} {} at head {}, {}; required checks verified)",
            self.by,
            self.link.authority.summary(),
            self.link.head_sha,
            self.link.lineage_summary()
        )
    }
}

/// What a manual link says about the delivery, for readers that settle
/// nothing on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LinkedDeliveryHead {
    pub(crate) pull_request: u64,
    pub(crate) url: String,
    pub(crate) head: String,
    /// The operator's own link, which approves the head. A session's link
    /// approves nothing.
    pub(crate) by_operator: bool,
}

/// The forge's answer for the pull request an operator is linking, read
/// before the task's write lock.
#[derive(Debug, Clone)]
pub(crate) struct ObservedManualDelivery {
    identity: PullRequestIdentity,
    repository: String,
    base_branch: String,
    authority: ManualLinkAuthority,
    reading: Option<String>,
    caller_machine_id: Option<String>,
}

/// Whether `by` is the label of an agent family or of one of its models.
fn names_an_agent(by: &str) -> bool {
    let by = by.trim();
    all_agent_families().contains(&by) || agent_from_model(by).is_some()
}

/// Whether the operator made this link in their own name: the writer is no
/// agent and is recorded as a person. A session served with operator
/// authority writes an operator's link too, but an agent wrote that one, and
/// it answers no rule that keeps the task for the operator. An entry that
/// records no actor is nobody's.
fn made_by_the_operator(link: &ManualDeliveryLink, by: &str, actor: Option<&RecordActor>) -> bool {
    link.is_operators()
        && !names_an_agent(by)
        && actor.is_some_and(|actor| actor.actor_kind == RecordActorKind::Human)
}

/// The refusal of a link whose writer cannot have held operator authority,
/// or cannot be attributed at all.
fn operator_only(id: &str, by: &str, actor: Option<&RecordActor>) -> OrbitError {
    if actor.is_some_and(|actor| actor.actor_kind == RecordActorKind::Unknown) {
        return OrbitError::PolicyDenied(format!(
            "task '{id}' cannot link a manually opened pull request: this session names no \
             agent, so the link could not be attributed to its writer. Link it from a session \
             that identifies its agent, or with the operator's own `orbit task update {id} \
             --delivery-pr <number> --delivery-head <commit>`"
        ));
    }
    OrbitError::PolicyDenied(format!(
        "task '{id}' cannot link a manually opened pull request as '{by}': only an operator \
         links a delivery, from their own `orbit task update` or from a session they served \
         with operator authority; managed runs and automation cannot"
    ))
}

fn link_refused(id: &str, reason: impl std::fmt::Display) -> OrbitError {
    OrbitError::InvalidInput(format!(
        "task '{id}' cannot link a manually opened pull request: {reason}"
    ))
}

/// The `owner/name` a GitHub pull request URL names, or `None` for any other
/// shape. The number must be the URL's own.
pub(in crate::app::task) fn pull_request_repository(url: &str, number: u64) -> Option<String> {
    let path = url.trim().strip_prefix("https://")?;
    let mut parts = path.split('/');
    let (_host, owner, name, kind, id) = (
        parts.next()?,
        parts.next()?,
        parts.next()?,
        parts.next()?,
        parts.next()?,
    );
    (parts.next().is_none()
        && !owner.is_empty()
        && !name.is_empty()
        && kind == "pull"
        && id == number.to_string())
    .then(|| format!("{owner}/{name}"))
}

/// Whether `entry`'s recorded writer can be a person or a session's agent at
/// all. A run, a routine or Orbit's own writer never links, whatever the
/// entry says.
fn written_by_a_caller(entry: &TaskHistoryEntry) -> bool {
    ManualLinkAuthority::OperatorSession.fits_writer(&entry.by, entry.actor.as_deref())
}

/// The pull request the task's newest operator link names.
pub(in crate::app::task) fn linked_manual_pull_request(
    history: &[TaskHistoryEntry],
) -> Result<Option<u64>, String> {
    Ok(newest_link(history)?.map(|(_, linked)| linked.link.pull_request))
}

/// Whether `entry` is a manual link, whoever wrote it.
pub(crate) fn links_a_delivery(entry: &TaskHistoryEntry) -> bool {
    entry.event == MANUAL_DELIVERY_LINKED_EVENT
}

/// Whether `entry` is a link the operator made themself, which approves a
/// delivery rather than handing one in. An unreadable link is not.
pub(crate) fn is_operator_link(entry: &TaskHistoryEntry) -> bool {
    read_link(entry).is_some_and(|linked| linked.is_ok_and(|linked| linked.by_the_operator))
}

/// The pull request and head the task's newest manual link names. An
/// unreadable link names none.
pub(crate) fn linked_delivery_head(history: &[TaskHistoryEntry]) -> Option<LinkedDeliveryHead> {
    let (_, linked) = newest_link(history).ok()??;
    let by_operator = linked.by_the_operator;
    Some(LinkedDeliveryHead {
        pull_request: linked.link.pull_request,
        url: linked.link.url,
        head: linked.link.head_sha,
        by_operator,
    })
}

/// The link `entry` records, or `None` when no admitted operator can have
/// written it: an entry whose writer does not fit the authority it records
/// counts for nothing. An unreadable note is an error.
fn read_link(entry: &TaskHistoryEntry) -> Option<Result<LinkedManualDelivery, String>> {
    if entry.event != MANUAL_DELIVERY_LINKED_EVENT || !written_by_a_caller(entry) {
        return None;
    }
    let Some(link) = entry
        .note
        .as_deref()
        .and_then(|note| serde_json::from_str::<ManualDeliveryLink>(note).ok())
    else {
        return Some(Err("its manual delivery link cannot be read".to_string()));
    };
    if !link
        .authority
        .fits_writer(&entry.by, entry.actor.as_deref())
    {
        return None;
    }
    let by_the_operator = made_by_the_operator(&link, &entry.by, entry.actor.as_deref());
    Some(Ok(LinkedManualDelivery {
        link,
        by: entry.by.clone(),
        at: entry.at,
        by_the_operator,
    }))
}

/// The newest link entry in `history` an admitted operator can have written,
/// with its position, or `None` when the task has none. An unreadable note is
/// an error: the newest link decides, and it cannot be read.
fn newest_link(
    history: &[TaskHistoryEntry],
) -> Result<Option<(usize, LinkedManualDelivery)>, String> {
    for (index, entry) in history.iter().enumerate().rev() {
        if let Some(linked) = read_link(entry) {
            return Ok(Some((index, linked?)));
        }
    }
    Ok(None)
}

/// The run lineage a link records for `task` now, or why a run still owns
/// the task's delivery.
fn current_lineage(rt: &Run, task: &Task) -> Result<ManualDeliveryLineage, String> {
    let Some(run_id) = task.job_run_id.as_deref() else {
        return Ok(ManualDeliveryLineage::NoRun);
    };
    if !rt.stored().task_run_is_local(task) {
        return Err(format!(
            "its run {run_id} belongs to another machine, which owns its delivery"
        ));
    }
    Ok(ManualDeliveryLineage::Run {
        run_id: run_id.to_string(),
    })
}

/// Why Orbit's own delivery of `task` stands in the way of a manual link, or
/// `None` when Orbit recorded and published none. A `github_pr` reference to
/// the linked pull request itself is only a reference; any other recorded
/// pull request, publication or handoff is a delivery the link must not
/// override.
pub(crate) fn managed_delivery(
    rt: &Run,
    task: &Task,
    pull_request: u64,
) -> Result<Option<String>, OrbitError> {
    let recorded = super::candidate::recorded_pull_requests(rt.stored(), task);
    let referenced_only = |number: &u64| {
        *number == pull_request
            && task.external_refs.iter().any(|reference| {
                reference.system == GITHUB_PR_EXTERNAL_REF_SYSTEM
                    && reference.id.parse::<u64>().ok() == Some(*number)
            })
    };
    if let Some(number) = recorded.iter().find(|number| !referenced_only(number)) {
        return Ok(Some(format!(
            "Orbit already recorded delivery pull request #{number} for it"
        )));
    }
    let jobs = TaskJob(rt);
    if let Some(publication) = jobs.stopped_publication_identity(task)? {
        return Ok(Some(format!(
            "its run already published pull request #{}",
            publication.number
        )));
    }
    if task::run_published_through_pipeline(rt, task)? {
        return Ok(Some(
            "its run already published a delivery through its pipeline".to_string(),
        ));
    }
    if let Some(receipt) = task::handoff_receipt(rt, task)? {
        return Ok(Some(format!(
            "its run already handed off pull request #{}",
            receipt.pull_request
        )));
    }
    Ok(None)
}

/// Refuse an update to task `id` that carries a link and also sets something
/// the link records: the contract its digest covers, or the run that decides
/// its lineage and base branch. The link is built from the task as it stands
/// before the write, so such a link would be stale as soon as it was stored.
/// Attached evidence counts, because it can resume a held run and rebind the
/// task to it. Checked before the forge is read and before anything is
/// written.
pub(crate) fn ensure_link_update_keeps_its_terms(
    id: &str,
    params: &TaskUpdateParams,
) -> Result<(), OrbitError> {
    let set = [
        ("description", params.description.is_some()),
        ("acceptance_criteria", params.acceptance_criteria.is_some()),
        ("job_run_id", params.job_run_id.is_some()),
        ("artifacts", !params.upsert_artifacts.is_empty()),
    ];
    let fields = set
        .into_iter()
        .filter(|(_, set)| *set)
        .map(|(field, _)| format!("`{field}`"))
        .collect::<Vec<_>>();
    if fields.is_empty() {
        return Ok(());
    }
    Err(link_refused(
        id,
        format_args!(
            "this update also sets {}, and a link must record the task's description, criteria \
             and run as they stand. Nothing was written. Make that change first, then link the \
             pull request in a second update",
            fields.join(", ")
        ),
    ))
}

/// Read the pull request an operator is linking to task `id` and check it
/// against what they stated, before the task's write lock is taken: the
/// forge read must not run under it. The bind exists only for a caller the
/// update handler admitted as an operator. [`manual_delivery_link_entry`]
/// rechecks the task and its writer under the lock.
pub(crate) fn observe_manual_delivery(
    rt: &Run,
    id: &str,
    bind: &ManualDeliveryBind,
) -> Result<ObservedManualDelivery, OrbitError> {
    let number = bind.pull_request;
    if number == 0 {
        return Err(link_refused(id, "the pull request number must be positive"));
    }
    if !is_sha1_commit_id(&bind.head_sha) {
        return Err(link_refused(
            id,
            "the delivered head must be a full 40-character commit id",
        ));
    }
    let task = task::get_task(rt.stored(), id)?;
    let base_branch = delivery_target_branch(rt.stored(), &task);
    let repo_root = rt.base().paths().repo_root.clone();
    let identity = rt
        .host()
        .task_pr_forge()
        .pull_request_identity(&repo_root, number)?
        .ok_or_else(|| {
            link_refused(
                id,
                format_args!(
                    "pull request #{number} is not an open or merged pull request the forge \
                     can identify in this workspace's repository"
                ),
            )
        })?;
    if identity.number != number {
        return Err(link_refused(
            id,
            format_args!(
                "the forge answered pull request #{} for #{number}",
                identity.number
            ),
        ));
    }
    let repository = pull_request_repository(&identity.url, number).ok_or_else(|| {
        link_refused(
            id,
            format_args!("pull request #{number} reports no repository-qualified URL"),
        )
    })?;
    if let Some(origin) = task::origin_repository(&repo_root)
        && !origin.eq_ignore_ascii_case(&repository)
    {
        return Err(link_refused(
            id,
            format_args!(
                "pull request #{number} belongs to repository {repository}, not this \
                 workspace's repository {origin}"
            ),
        ));
    }
    if !identity.head_sha.eq_ignore_ascii_case(&bind.head_sha) {
        return Err(link_refused(
            id,
            format_args!(
                "pull request #{number} is at head {}, not the stated head {}",
                identity.head_sha, bind.head_sha
            ),
        ));
    }
    if identity.base_branch != base_branch {
        return Err(link_refused(
            id,
            format_args!(
                "pull request #{number} targets {}, not the task's delivery branch \
                 {base_branch}; a link never moves a delivery to another branch",
                identity.base_branch
            ),
        ));
    }
    Ok(ObservedManualDelivery {
        identity,
        repository,
        base_branch,
        authority: bind.authority,
        reading: bind.reading.clone(),
        caller_machine_id: bind.caller_machine_id.clone(),
    })
}

/// The history entry that links task `task` to the observed pull request, or
/// `None` when the same link already stands. Called under the task's write
/// lock by the update that carries the link, so the entry lands with that
/// write or not at all.
///
/// `by` is the label the update writes under. With the actor the write
/// boundary records for this write, it must fit the authority the caller was
/// admitted with: Orbit's own writers and automation never link, a person's
/// own command never writes as an agent, and a session that names no agent
/// cannot be attributed. `resulting_status` is the status the same write
/// leaves the task in.
pub(crate) fn manual_delivery_link_entry(
    rt: &Run,
    task: &Task,
    observed: &ObservedManualDelivery,
    resulting_status: TaskStatus,
    by: &str,
) -> Result<Option<TaskHistoryEntry>, OrbitError> {
    let id = task.id.as_str();
    let actor = task::current_task_write_provenance().and_then(|write| write.actor);
    if !observed.authority.fits_writer(by, actor.as_deref()) {
        return Err(operator_only(id, by, actor.as_deref()));
    }
    if !LINKABLE_STATUSES.contains(&resulting_status) {
        return Err(link_refused(
            id,
            format_args!(
                "it would be '{resulting_status}'; link a delivery while the task is blocked, \
                 in-progress or review"
            ),
        ));
    }
    if let Some(live) = task::live_task_delivery(rt.stored(), task) {
        return Err(link_refused(
            id,
            format_args!("{live}; that run owns its delivery"),
        ));
    }
    if TaskWorkspaceAuto(rt.stored())
        .live_leaf_task_ids()?
        .contains(id)
    {
        return Err(link_refused(
            id,
            "a live `run auto` leaf carries it; that run owns its delivery",
        ));
    }
    let target = delivery_target_branch(rt.stored(), task);
    if target != observed.base_branch {
        return Err(link_refused(
            id,
            format_args!(
                "its delivery branch became {target} while pull request #{} was read against {}",
                observed.identity.number, observed.base_branch
            ),
        ));
    }
    let number = observed.identity.number;
    if let Some(managed) = managed_delivery(rt, task, number)? {
        return Err(link_refused(
            id,
            format_args!(
                "{managed}; a manual link never replaces a delivery Orbit recorded. Settle \
                 that delivery with `orbit task settle-merged {id}`"
            ),
        ));
    }
    let lineage = current_lineage(rt, task).map_err(|reason| link_refused(id, reason))?;
    let history = task::get_task_history(rt.stored(), id)?;
    let standing = newest_link(&history).map_err(|reason| link_refused(id, reason))?;
    let mut link = ManualDeliveryLink {
        workspace_id: rt.base().workspace_id()?,
        repository: observed.repository.clone(),
        url: observed.identity.url.clone(),
        pull_request: number,
        head_sha: observed.identity.head_sha.to_ascii_lowercase(),
        head_branch: observed.identity.head_branch.clone(),
        base_branch: observed.base_branch.clone(),
        lineage,
        task_spec_digest: task.spec_digest(),
        authority: observed.authority,
        reading: observed.reading.clone(),
        session: (observed.authority == ManualLinkAuthority::AgentSession)
            .then(|| {
                SessionLink::reported(
                    by,
                    actor.as_deref(),
                    observed.caller_machine_id.clone(),
                    !observed.identity.merged,
                )
            })
            .flatten(),
        supersedes: None,
    };
    if let Some((index, standing)) = standing {
        let since = &history[index..];
        // The same delivery written again changes nothing, unless it is the
        // operator's own link where an agent's stood, or the other way round.
        let by_the_operator = made_by_the_operator(&link, by, actor.as_deref());
        if standing.link.same_delivery(&link)
            && standing.by_the_operator == by_the_operator
            && !shelved_since(since)
        {
            return Ok(None);
        }
        // An agent's link of the head the operator linked themself would take
        // their approval back.
        if standing.by_the_operator
            && !by_the_operator
            && standing.link.pull_request == link.pull_request
            && standing.link.head_sha == link.head_sha
            && !shelved_since(since)
        {
            return Ok(None);
        }
        if link.session.is_some() {
            if standing.link.session.is_none() {
                return Err(link_refused(
                    id,
                    format_args!(
                        "an operator linked pull request #{}, and a session's link never \
                         replaces an operator's",
                        standing.link.pull_request
                    ),
                ));
            }
            // A link written again after the merge would only replace the
            // one that can close the task with one that cannot.
            if session_link::repeats_after_merge(&standing.link, &link)
                && stale_reason(rt, task, since, &standing.link).is_none()
            {
                return Ok(None);
            }
        }
        link.supersedes = Some(SupersededManualDelivery {
            pull_request: standing.link.pull_request,
            head_sha: standing.link.head_sha,
        });
    }
    let note = serde_json::to_string(&link)
        .map_err(|error| OrbitError::Execution(format!("encode manual delivery link: {error}")))?;
    Ok(Some(
        TaskHistoryEntry::new(Utc::now(), by, MANUAL_DELIVERY_LINKED_EVENT).with_note(Some(note)),
    ))
}

/// Whether the task left its delivery after the entries began: it was
/// shelved, rejected, archived or completed. A link does not survive that.
fn shelved_since(since_link: &[TaskHistoryEntry]) -> bool {
    since_link.iter().skip(1).any(|entry| {
        entry
            .to_status
            .is_some_and(|status| !LINKABLE_STATUSES.contains(&status))
    })
}

/// Why `linked` no longer binds `task`, or `None` while it stands.
fn stale_reason(
    rt: &Run,
    task: &Task,
    since_link: &[TaskHistoryEntry],
    link: &ManualDeliveryLink,
) -> Option<String> {
    match rt.base().workspace_id() {
        Ok(workspace) if workspace == link.workspace_id => {}
        Ok(_) => return Some("it was recorded for another workspace".to_string()),
        Err(error) => return Some(format!("this workspace cannot be identified: {error}")),
    }
    if let Some(origin) = task::origin_repository(&rt.base().paths().repo_root)
        && !origin.eq_ignore_ascii_case(&link.repository)
    {
        return Some(format!(
            "it names repository {}, not this workspace's repository {origin}",
            link.repository
        ));
    }
    match current_lineage(rt, task) {
        Ok(lineage) if lineage == link.lineage => {}
        Ok(ManualDeliveryLineage::Run { run_id }) => {
            return Some(format!(
                "run {run_id} was bound to the task after it was recorded"
            ));
        }
        Ok(ManualDeliveryLineage::NoRun) => {
            return Some("the run it was recorded after is no longer the task's run".to_string());
        }
        Err(reason) => return Some(reason),
    }
    let target = delivery_target_branch(rt.stored(), task);
    if target != link.base_branch {
        return Some(format!(
            "it targets {}, and the task's delivery branch is now {target}",
            link.base_branch
        ));
    }
    if !task.spec_digest_matches(&link.task_spec_digest) {
        return Some(
            "the task's description or acceptance criteria changed after it was recorded"
                .to_string(),
        );
    }
    shelved_since(since_link)
        .then(|| "the task left its delivery after it was recorded".to_string())
}

/// The operator link that may settle `task`, `Ok(None)` when it has none or
/// Orbit's own delivery takes precedence, or why its link no longer stands.
pub(super) fn standing_manual_link(
    rt: &Run,
    task: &Task,
) -> Result<Option<LinkedManualDelivery>, String> {
    let history = task::get_task_history(rt.stored(), &task.id)
        .map_err(|error| format!("its history cannot be read: {error}"))?;
    let Some((index, linked)) = newest_link(&history)? else {
        return Ok(None);
    };
    let relink = format!(
        "an operator links the delivered head again with `orbit task update {} --delivery-pr \
         <number> --delivery-head <commit>`",
        task.id
    );
    if let Some(stale) = stale_reason(rt, task, &history[index..], &linked.link) {
        return Err(format!(
            "its manual delivery link to pull request #{} is stale: {stale}; {relink}",
            linked.link.pull_request
        ));
    }
    match managed_delivery(rt, task, linked.link.pull_request) {
        Ok(None) => Ok(Some(linked)),
        // Orbit's own delivery decides; the link overrides nothing.
        Ok(Some(_)) => Ok(None),
        Err(error) => Err(format!(
            "its manual delivery link cannot be checked against its runs: {error}"
        )),
    }
}

/// The settlement of a linked task from `merged`: the linked pull request,
/// merged at exactly the linked head into the linked base. `Ok(None)` when
/// the linked pull request is not among `merged`; any other difference is a
/// refusal the sweep records on the task.
pub(super) fn linked_delivery_merge<'a>(
    task_id: &str,
    linked: &LinkedManualDelivery,
    merged: impl IntoIterator<Item = &'a MergedPullRequest>,
) -> Result<Option<DeliveryLanding>, SweepMergeError> {
    let link = &linked.link;
    let Some(merged) = merged
        .into_iter()
        .find(|merged| merged.pull.number == link.pull_request)
    else {
        return Ok(None);
    };
    let number = link.pull_request;
    let refuse = |code: MergeSettlementRefusalCode, differs: String| {
        Err(SweepMergeError::refused(
            task_id,
            MergeSettlementRefusal {
                code,
                pull_request: number,
                head_sha: merged.head_sha.clone(),
                merge_commit: Some(merged.merge_commit.clone()),
                reason: format!(
                    "pull request #{number} merged, but it does not match the task's manual \
                     delivery link: {differs}. Review the merged pull request, then link the \
                     delivered head again with `orbit task update {task_id} --delivery-pr \
                     {number} --delivery-head <commit>`, or keep the task open"
                ),
            },
        ))
    };
    let repository = pull_request_repository(&merged.url, number);
    if repository.as_deref() != Some(link.repository.as_str()) || merged.url != link.url {
        return refuse(
            MergeSettlementRefusalCode::SettlementRefused,
            format!("repository {} (linked {})", merged.url, link.url),
        );
    }
    if merged.pull.head_branch != link.head_branch {
        return refuse(
            MergeSettlementRefusalCode::SettlementRefused,
            format!(
                "head branch {} (linked {})",
                merged.pull.head_branch, link.head_branch
            ),
        );
    }
    if merged.base_branch != link.base_branch {
        return refuse(
            MergeSettlementRefusalCode::SettlementRefused,
            format!(
                "merged into {} (linked base {})",
                merged.base_branch, link.base_branch
            ),
        );
    }
    if !orbit_types::plugin::is_sha1_commit_id(&merged.merge_commit) {
        return refuse(
            MergeSettlementRefusalCode::UnverifiedMergedHead,
            "invalid merge commit".into(),
        );
    }
    if !merged.head_sha.eq_ignore_ascii_case(&link.head_sha) {
        return refuse(
            MergeSettlementRefusalCode::UnverifiedMergedHead,
            format!(
                "merged head {} (linked head {})",
                merged.head_sha, link.head_sha
            ),
        );
    }
    // A session's first link after the merge cannot establish which version
    // it delivered. A link already recorded for the open PR can.
    if link
        .session
        .as_ref()
        .is_some_and(|session| !session.open_at_link || merged.merged_at <= linked.at)
    {
        return refuse(
            MergeSettlementRefusalCode::NotApproved,
            "the session's link was not written while the pull request was open".into(),
        );
    }
    Ok(Some(DeliveryLanding {
        manual_link: Some(linked.clone()),
        ..DeliveryLanding::exact(merged.clone())
    }))
}
