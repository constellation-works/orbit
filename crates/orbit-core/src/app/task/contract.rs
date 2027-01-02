//! The task app's command and outcome contract: what a surface sends and what
//! `exec` answers.

use orbit_common::OrbitError;
use orbit_common::governance::decision::DecisionVerb;
use orbit_common::governance::task::TaskVerb;
use orbit_store::TaskCompletionByComplexity;
use orbit_tools::{ActivityBinding, ReservationOwnerContext};
use orbit_types::identity::HumanCrew;
use orbit_types::task::{DecisionRequest, PilotAdmissionOperatorRecord, Task, TaskStatus};
use orbit_types::tool::ToolSessionContext;
use orbit_types::workflow::JobRun;
use orbit_types::workspace::WorkspacePublicationBinding;
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use super::bundle_publication::PublicationRestoreOutcome;
use super::dispatch::unexpected_outcome;
use super::{
    AttachmentPolicy, CouncilStatus, DashboardClose, DecisionApplyTool, DecisionChannelInfo,
    ExternalMergeSettlement, InfraBlockedTask, ListedAnswer, ListedTask, LockContentionReport,
    PostDeployOperatorRecord, ProposedTaskInput, PublicationInspection, PublicationPublishOutcome,
    ScreenedTaskWrite, StandingActCommand, StandingActList, StandingActWritten, TaskCreateInput,
    TaskListFilter, TaskListQuery, TaskPage, TaskResidentTicket, TaskRiskinessEstimator, TaskRow,
    TaskUpdateInput, TaskWriteMetadata, TransientInfraBlockedTask,
};
use crate::app::exec::DashboardOrigin;
use crate::migrate::task_bundle::{
    ExportOutcome, ExportSelection, ImportConflictPolicy, ImportOutcome, ReindexOutcome,
};

macro_rules! outcome_accessors {
    ($($(#[$doc:meta])* $method:ident => $variant:ident($inner:ty)),* $(,)?) => {
        impl Outcome {
            $(
                $(#[$doc])*
                pub fn $method(self) -> Result<$inner, crate::Error> {
                    match self {
                        Self::$variant(inner) => Ok(inner),
                        _ => Err(unexpected_outcome(stringify!($variant))),
                    }
                }
            )*
        }
    };
}

/// What a task write needs from `codebase` [ORB-22625]: the transition into
/// done records the landed delivery's diff stats. `codebase` owns the landed
/// rows and sits above `task`, so a direct call from here would climb into
/// it; `app::codebase` implements this port on a struct holding the runtime,
/// bound in `app::port`.
pub(crate) trait TaskCodebasePort {
    /// On `task`'s transition into done from `previous_status`, record the
    /// diff stats of the landing its history's receipt names. Never fails
    /// the write: a missing commit or a store error is logged.
    fn record_landed_diff_stats_on_done(
        &self,
        previous_status: orbit_types::task::TaskStatus,
        task: &orbit_types::task::Task,
    );
}

/// One task command.
pub enum Command<'a> {
    /// A verb of the task operation registry.
    Operation(TaskVerb, Input<'a>),
    /// A verb of the decision operation registry.
    Decision(DecisionVerb, Input<'a>),
    /// Archive a task in any status.
    Archive(Archive),
    /// The lock contention across the backlog: `orbit task locks contention`.
    Contention,
    /// The infra-blocked tasks, requeueing the cleared ones on `confirm`.
    RecheckBlocked {
        /// Return the cleared tasks to backlog.
        confirm: bool,
    },
    /// Settle tasks whose delivery pull request merged outside Orbit.
    SettleMerged(SettleMerged),
    /// Pack task bundles into an archive.
    Export {
        /// Task-registry workspace to export from; the bound one when absent.
        task_workspace: Option<String>,
        /// Which tasks to export.
        selection: ExportSelection,
        /// The archive to write.
        output: PathBuf,
    },
    /// Unpack an archive of task bundles.
    Import {
        /// The archive to read.
        archive: PathBuf,
        /// Task-registry workspace to import into; the bound one when absent.
        task_workspace: Option<String>,
        /// What to do with a task id that already exists.
        on_conflict: ImportConflictPolicy,
    },
    /// Rebuild the task index from the bundles on disk.
    Reindex {
        /// Task-registry workspace to reindex; the bound one when absent.
        task_workspace: Option<String>,
    },
    /// The task-publication and recovery workflow.
    Publication(Publication),
    /// A record the dashboard's operator writes that has no registry verb.
    Record(Box<DashboardWrite>),
    /// A read model the dashboard takes.
    Read(Read),
    /// The host's standing acts: `orbit decision act`.
    StandingAct(StandingActCommand),
    /// The act council's settings and switch: `orbit decision council show`.
    CouncilShow,
    /// The council's approvals beside what the operator did: `orbit decision
    /// council report`.
    CouncilReport,
    /// The standing act a command line would match in a directory: `orbit
    /// decision act check`. It changes nothing.
    ActCheck {
        /// The command line, as a `free_form` act would carry it.
        line: String,
        /// The absolute directory it would run in.
        cwd: PathBuf,
    },
}

impl Command<'static> {
    /// The command of one dashboard write. A write that is a registry verb
    /// is that verb's command, so it ends in the arm the command line and
    /// the tool reach.
    pub fn dashboard(write: DashboardWrite) -> Self {
        let input = |write| Input {
            request: Request::Dashboard(Box::new(write)),
        };
        match &write.action {
            DashboardAction::Add { .. } => Self::Operation(TaskVerb::Add, input(write)),
            DashboardAction::Update { .. }
            | DashboardAction::Comment { .. }
            | DashboardAction::Approve { .. } => Self::Operation(TaskVerb::Update, input(write)),
            DashboardAction::Reject { .. } => Self::Operation(TaskVerb::Reject, input(write)),
            DashboardAction::Requeue { .. } => Self::Operation(TaskVerb::Requeue, input(write)),
            DashboardAction::AnswerDecision { .. } => {
                Self::Decision(DecisionVerb::Answer, input(write))
            }
            DashboardAction::Close { .. }
            | DashboardAction::Reopen { .. }
            | DashboardAction::AnswerListed { .. }
            | DashboardAction::Archive { .. }
            | DashboardAction::SettleMerged { .. }
            | DashboardAction::PilotAdmission { .. }
            | DashboardAction::PostDeploy { .. }
            | DashboardAction::RunNextStep { .. }
            | DashboardAction::Propose(_) => Self::Record(Box::new(write)),
        }
    }
}

/// What a registry verb is called with.
pub struct Input<'a> {
    pub(super) request: Request<'a>,
}

impl Input<'static> {
    /// A request's fields, named as the verb's spec names them.
    pub fn new(fields: Map<String, Value>) -> Self {
        Self {
            request: Request::Fields(Value::Object(fields)),
        }
    }
}

impl<'a> Input<'a> {
    /// The call the generic tool entry admitted: its input and its caller.
    pub(crate) fn from_tool_entry(input: Value, call: ToolCall<'a>) -> Self {
        Self {
            request: Request::Tool(input, Box::new(call)),
        }
    }

    /// The fields a request names, for the audit row's target.
    pub(super) fn fields(&self) -> &Value {
        match &self.request {
            Request::Fields(fields) | Request::Tool(fields, _) => fields,
            Request::Dashboard(_) => &Value::Null,
        }
    }

    /// The dashboard write this input carries, when the dashboard sent it.
    pub(super) fn dashboard_write(&self) -> Option<&DashboardWrite> {
        match &self.request {
            Request::Dashboard(write) => Some(write),
            Request::Fields(_) | Request::Tool(..) => None,
        }
    }
}

/// The form a registry verb's request arrived in.
pub(super) enum Request<'a> {
    /// Fields under the verb's spec, from a command line or a server.
    Fields(Value),
    /// The call the generic tool entry admitted.
    Tool(Value, Box<ToolCall<'a>>),
    /// A typed write from the dashboard.
    Dashboard(Box<DashboardWrite>),
}

/// Everything the tool entry knows about *who* is making a call.
///
/// Grouped rather than passed as four more parameters because the flows
/// consume different subsets of it: attribution for a persisted record, the
/// reservation owner for a lock write, and the session itself for the one
/// operation whose decision depends on the caller.
pub(crate) struct ToolCaller<'a> {
    pub(crate) session_context: &'a ToolSessionContext,
    pub(crate) agent: Option<String>,
    pub(crate) model: Option<String>,
    pub(crate) reservation_owner: Option<ReservationOwnerContext>,
    /// The managed activity the dispatching host attested for this call.
    pub(crate) activity: Option<&'a ActivityBinding>,
}

/// A tool call as the generic tool entry admitted it.
pub(crate) struct ToolCall<'a> {
    pub(crate) caller: ToolCaller<'a>,
    /// The caller holds operator capability and names no agent.
    pub(crate) operator: bool,
    /// The authenticated resident cycle's action key, when one made the call.
    pub(crate) resident_action_key: Option<&'a str>,
    pub(crate) resident_ticket: Option<&'a dyn TaskResidentTicket>,
}

/// Archive one task.
pub struct Archive {
    /// The task.
    pub id: String,
    /// Archive even if a live local run owns the task.
    pub force: bool,
}

/// Which merged deliveries to settle.
pub enum SettleMerged {
    /// Every task whose delivery merged recently.
    All,
    /// One task, reading each of its pull requests.
    Task {
        /// The task.
        id: String,
    },
    /// One task whose refused follower handoff was rescued by hand.
    RecoveredClaim {
        /// The task.
        id: String,
        /// The owner-recovered follower claim.
        claim: String,
        /// The merged delivery pull request.
        pull_request: u64,
        /// The original published head commit the operator attests.
        published_head: String,
    },
}

/// One command of the task-publication workflow.
pub enum Publication {
    /// Publish the bound workspace's task snapshot.
    Publish {
        /// What to do with attachments.
        policy: AttachmentPolicy,
    },
    /// The bound publication's recorded and remote state.
    Status,
    /// Read a published snapshot.
    Inspect(PublicationSource),
    /// Restore a published snapshot into this workspace's task store.
    Restore {
        /// The snapshot to restore.
        source: PublicationSource,
        /// Accept a destination that already holds the identical snapshot.
        allow_identical_retry: bool,
    },
}

/// The publication a consumer names.
#[derive(Clone)]
pub struct PublicationSource {
    /// The workspace the snapshot was published from.
    pub workspace_id: String,
    /// The source repository's remote.
    pub source_repository_fingerprint: String,
    /// The publication.
    pub publication_id: String,
    /// The machine holding publication authority.
    pub authority_machine_id: String,
    /// The publication remote.
    pub remote: String,
    /// The publication branch.
    pub branch: String,
    /// One commit of the publication; its tip when absent.
    pub commit: Option<String>,
}

/// One write from the dashboard, and what its mutation row records.
pub struct DashboardWrite {
    /// The mutation row's verb.
    pub verb: &'static str,
    /// The record the request names, when it names one.
    pub target_id: Option<String>,
    /// The forwarding caller, when the request came through another host.
    pub caller: Option<String>,
    /// The role recorded for the write; resolved from `model` when absent.
    pub role: Option<String>,
    /// The model the request attributes the write to.
    pub model: Option<String>,
    /// The mutation row's detail.
    pub detail: Value,
    /// Where the dashboard request came from, for a governed write's audit row.
    pub origin: DashboardOrigin,
    /// What to write.
    pub action: DashboardAction,
}

/// The governed dashboard writes of the task app, for early session admission
/// before request parsing or workspace work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DashboardOperation {
    /// Close a task and stop its own active runs.
    Close,
    /// Take back a close made on the dashboard.
    Reopen,
    /// Give several tasks the same answer.
    AnswerList,
    /// Requeue a blocked task or discard its published candidate.
    Requeue,
    /// Settle a task whose delivery pull request merged outside Orbit.
    SettleMerged,
    /// Record an operator verdict on a task-pilot admission hold.
    PilotAdmission,
    /// Record an operator measurement of an owed post-deploy criterion.
    PostDeploy,
    /// Run a blocked task's next step as the operator.
    NextStepRun,
    /// Capture a proposed task from a frozen submission.
    Propose,
}

/// What one dashboard write does.
pub enum DashboardAction {
    /// Close a dashboard task after explicit operator confirmation.
    Close {
        /// The task.
        id: String,
        /// Target status and confirmed runs.
        request: DashboardClose,
    },
    /// Take back the operator's own close, while nothing was built on it.
    Reopen {
        /// The task.
        id: String,
    },
    /// Give one task of a list the answer all of them get.
    AnswerListed {
        /// The task, as the operator saw it.
        entry: ListedTask,
        /// The answer.
        answer: ListedAnswer,
        /// The label a single answer records.
        author: String,
    },
    /// Create a task.
    Add {
        /// The task's creation fields.
        input: Box<TaskCreateInput>,
        /// Whether the request carried the retired `comment` field to ignore with a warning.
        ignored_legacy_comment: bool,
        /// Store context selectors whose targets do not exist yet.
        allow_missing_context: bool,
    },
    /// Apply a partial update.
    Update {
        /// The task.
        id: String,
        /// The update fields to validate and apply.
        input: Box<TaskUpdateInput>,
        /// Store context selectors whose targets do not exist yet.
        allow_missing_context: bool,
        /// The note recorded with a status change.
        status_note: Option<String>,
    },
    /// Append a human comment.
    Comment {
        /// The task.
        id: String,
        /// The comment.
        message: String,
        /// The human author.
        author: String,
    },
    /// Approve a task in review.
    Approve {
        /// The task.
        id: String,
        /// The approval note.
        note: Option<String>,
        /// A comment recorded with the approval.
        comment: Option<String>,
        /// Why a task in review closes although nothing landed for it.
        lands_nothing: Option<String>,
    },
    /// Reject a task.
    Reject {
        /// The task.
        id: String,
        /// The rejection note.
        note: String,
        /// A comment recorded with the rejection.
        comment: Option<String>,
    },
    /// Return a blocked task to backlog, or discard its candidate.
    Requeue {
        /// The task.
        id: String,
        /// Why; recorded with the decision.
        reason: String,
        /// Discard the published candidate instead of resuming it.
        discard_candidate: bool,
        /// The actor recorded in task history.
        actor: &'static str,
    },
    /// Answer a decision request as a human.
    AnswerDecision {
        /// The decision request.
        id: String,
        /// The chosen answer.
        answer: String,
        /// A note recorded with the answer.
        note: Option<String>,
        /// The human author.
        author: String,
    },
    /// Archive a task in any status.
    Archive {
        /// The task.
        id: String,
        /// Archive even if a live local run owns the task.
        force: bool,
    },
    /// Settle one task whose delivery merged outside Orbit.
    SettleMerged {
        /// The task.
        id: String,
        /// The actor recorded in task history.
        actor: &'static str,
    },
    /// Record the operator's pilot admission verdict.
    PilotAdmission {
        /// The task.
        id: String,
        /// The verdict and its evidence.
        record: PilotAdmissionOperatorRecord,
        /// The actor recorded in task history.
        actor: &'static str,
    },
    /// Record a post-deploy criterion's measurement.
    PostDeploy {
        /// The task.
        id: String,
        /// The criterion, its outcome and the evidence.
        record: PostDeployOperatorRecord,
        /// The actor recorded in task history.
        actor: &'static str,
    },
    /// Create a proposed task from a frozen submission.
    Propose(Box<ProposedTaskInput>),
    /// Run a blocked task's next step once, as the operator, when its call
    /// is still the one its card showed.
    RunNextStep {
        /// The task.
        id: String,
        /// The step: `resume` or `requeue`.
        step: String,
        /// The tool the card showed.
        tool: String,
        /// The input the card showed.
        input: Value,
        /// The inputs the step needs, typed at the press.
        values: BTreeMap<String, String>,
    },
}

/// One read model of the dashboard.
pub enum Read {
    /// Task pages of the bound workspace.
    Pages {
        /// Names the pages. It receives the workspace's id, which a
        /// continuation cursor is bound to.
        select: PageSelect,
        /// A task whose detail the page holding it answers.
        detail: Option<String>,
        /// The riskiness model the rows and the detail are estimated from.
        riskiness: Option<Arc<dyn TaskRiskinessEstimator>>,
        /// Whether the detail reports a published candidate.
        detail_candidate: bool,
    },
    /// One task's row, with the statuses of its dependencies.
    Row {
        /// The task.
        id: String,
    },
    /// The dashboard's detail of a row this workspace answered.
    Detail {
        /// The row.
        read: Box<RowRead>,
        /// The riskiness model the detail is estimated from.
        riskiness: Option<Arc<dyn TaskRiskinessEstimator>>,
        /// Whether the detail reports a published candidate.
        include_candidate: bool,
        /// Whether open decisions use deferred board summaries.
        defer_decision_options: bool,
    },
    /// The dashboard's summary rows of this workspace's tasks, in order.
    Rows(Box<RowsRead>),
    /// The live lock and reservation snapshot.
    Locks,
    /// The status distribution of tasks per complexity.
    CompletionByComplexity,
    /// The card a press of a blocked task's next step shows.
    NextStep {
        /// The task.
        id: String,
        /// The step: `resume` or `requeue`.
        step: String,
    },
    /// Whether the task's pull request now waits only for a person.
    AwaitedApproval {
        /// The task.
        id: String,
    },
}

/// Names the task pages to read once the workspace's id is known.
pub struct PageSelect(pub(super) Box<SelectPages>);

impl PageSelect {
    /// Select pages with `select`, called with the bound workspace's id.
    pub fn new(
        select: impl FnOnce(&str) -> Result<PageSelection, OrbitError> + Send + 'static,
    ) -> Self {
        Self(Box::new(select))
    }
}

/// Names the pages of the workspace whose id it is called with.
type SelectPages = dyn FnOnce(&str) -> Result<PageSelection, OrbitError> + Send;

/// The task pages one read asks for.
pub enum PageSelection {
    /// One page.
    One(TaskListQuery),
    /// One page per filter and limit, selected in one batch under `query`.
    Sections {
        /// The fields every section shares.
        query: TaskListQuery,
        /// Each section's filter and limit.
        sections: Vec<(TaskListFilter, usize)>,
    },
}

/// What a command answers.
pub enum Outcome {
    /// A registry verb's answer, or another JSON document.
    Answer(Value),
    /// A tool call's answer and the id it persisted, for the tool entry.
    ToolAnswer(Value, Option<String>),
    /// A task write from the command line.
    Written(Box<Written>),
    /// A lock reservation's answer; a refused one exits non-zero.
    Reservation(Value),
    /// A task's full record, with what the command line shows beside it.
    Shown(Box<Shown>),
    /// The backlog's lock contention report.
    Contention(LockContentionReport),
    /// The infra-blocked tasks and the ones requeued.
    Rechecked(Rechecked),
    /// The settled tasks.
    Settled(Vec<ExternalMergeSettlement>),
    /// What an export packed.
    Exported(ExportOutcome),
    /// What an import unpacked.
    Imported(ImportOutcome),
    /// What a reindex rebuilt.
    Reindexed(ReindexOutcome),
    /// A published snapshot and its binding.
    Published(Box<(WorkspacePublicationBinding, PublicationPublishOutcome)>),
    /// A publication binding and, once it has a snapshot, the remote's.
    PublicationStatus(Box<(WorkspacePublicationBinding, Option<PublicationInspection>)>),
    /// A published snapshot.
    Inspected(Box<PublicationInspection>),
    /// What a restore wrote.
    Restored(PublicationRestoreOutcome),
    /// A decision request after a write.
    DecisionRequest(Box<DecisionRequest>),
    /// A decision channel after a write.
    Channel(DecisionChannelInfo),
    /// This host's decision channels.
    Channels(Vec<DecisionChannelInfo>),
    /// A decision apply tool after an allow or revoke.
    ApplyTool(Box<DecisionApplyTool>),
    /// This host's allowed decision apply tools.
    ApplyTools(Vec<DecisionApplyTool>),
    /// This host's standing acts.
    StandingActs(Box<StandingActList>),
    /// A standing act after a change.
    StandingAct(Box<StandingActWritten>),
    /// The act council's settings and switch.
    Council(Box<CouncilStatus>),
    /// The standing act a line would match, or why it matches none.
    ActCheck(Box<orbit_config::ActAllowCheck>),
    /// A dashboard write that answers the task.
    Screened(Box<ScreenedWrite>),
    /// A task after a record was written on it.
    Task(Box<Task>),
    /// The id of a created task.
    Created(String),
    /// A write with nothing to answer.
    Done,
    /// Task pages.
    Pages(TaskPages),
    /// One task's row.
    Row(Box<RowRead>),
    /// Rendered task rows.
    Rows(Vec<Value>),
    /// Task counts per complexity.
    Completion(Vec<TaskCompletionByComplexity>),
}

impl Outcome {
    /// A tool call's answer and the id it persisted.
    pub(crate) fn into_tool_answer(self) -> Result<(Value, Option<String>), crate::Error> {
        match self {
            Self::ToolAnswer(value, persisted) => Ok((value, persisted)),
            _ => Err(unexpected_outcome("ToolAnswer")),
        }
    }
}

/// A command-line task write: the stored task's full record and the write's
/// notices.
pub struct Written {
    /// The full-record projection of the stored task.
    pub document: Value,
    /// The stored task.
    pub task: Task,
    /// What the write established beside the stored task.
    pub metadata: TaskWriteMetadata,
}

/// A task's full record as the command line shows it.
pub struct Shown {
    /// The tool's answer.
    pub answer: Value,
    /// The registered workspace the record was read from: its id and name.
    pub workspace: Option<(String, String)>,
    /// The status of each relation target that has one.
    pub relation_statuses: BTreeMap<String, TaskStatus>,
    /// The task's run, when it is active or in review and names one. `None`
    /// inside means the run could not be read.
    pub run: Option<Option<JobRun>>,
}

/// The infra-blocked tasks of one recheck.
pub struct Rechecked {
    /// Tasks blocked by a missing provider launcher.
    pub found: Vec<InfraBlockedTask>,
    /// Tasks blocked by transient infrastructure.
    pub transient: Vec<TransientInfraBlockedTask>,
    /// The launcher-blocked tasks this recheck requeued.
    pub requeued: Vec<InfraBlockedTask>,
    /// The transient-blocked tasks this recheck requeued.
    pub transient_requeued: Vec<TransientInfraBlockedTask>,
}

/// A dashboard write that answers the task it wrote.
pub struct ScreenedWrite {
    /// The write.
    pub written: ScreenedTaskWrite,
    /// The dashboard's full record of the task. The write stands when the
    /// record cannot be rendered.
    pub document: Result<Value, OrbitError>,
    /// The human crew the task is assigned to, when it is one.
    pub human_crew: Option<HumanCrew>,
}

/// Task pages of one workspace.
pub struct TaskPages {
    /// The workspace's id.
    pub workspace_id: String,
    /// The pages, in the order they were selected. A failed read is
    /// answered beside the workspace, which was resolved.
    pub pages: Result<Vec<PageRead>, OrbitError>,
}

/// One task page, rendered for the dashboard.
pub struct PageRead {
    /// The page.
    pub page: TaskPage,
    /// The summary row of each of the page's tasks, in page order.
    pub items: Vec<Value>,
    /// The detail of the read's `detail` task, when this page holds it.
    pub detail: Option<Result<Value, OrbitError>>,
}

/// Rows of one workspace to render as dashboard summary rows.
pub struct RowsRead {
    /// The rows.
    pub rows: Vec<TaskRow>,
    /// The riskiness model the rows are estimated from.
    pub riskiness: Option<Arc<dyn TaskRiskinessEstimator>>,
}

/// One task's row.
pub struct RowRead {
    /// The row.
    pub row: TaskRow,
    /// The status of each of the task's dependencies. A failed lookup is
    /// answered beside the row, which was read.
    pub dependency_statuses: Result<BTreeMap<String, TaskStatus>, OrbitError>,
}

outcome_accessors! {
    /// The JSON answer.
    into_answer => Answer(Value),
    /// The command-line task write.
    into_written => Written(Box<Written>),
    /// The lock reservation's answer.
    into_reservation => Reservation(Value),
    /// The task record the command line shows.
    into_shown => Shown(Box<Shown>),
    /// The lock contention report.
    into_contention => Contention(LockContentionReport),
    /// The rechecked infra-blocked tasks.
    into_rechecked => Rechecked(Rechecked),
    /// The settled tasks.
    into_settled => Settled(Vec<ExternalMergeSettlement>),
    /// The export.
    into_exported => Exported(ExportOutcome),
    /// The import.
    into_imported => Imported(ImportOutcome),
    /// The reindex.
    into_reindexed => Reindexed(ReindexOutcome),
    /// The published snapshot and its binding.
    into_published => Published(Box<(WorkspacePublicationBinding, PublicationPublishOutcome)>),
    /// The publication binding and the remote's snapshot.
    into_publication_status =>
        PublicationStatus(Box<(WorkspacePublicationBinding, Option<PublicationInspection>)>),
    /// The published snapshot.
    into_inspected => Inspected(Box<PublicationInspection>),
    /// The restore.
    into_restored => Restored(PublicationRestoreOutcome),
    /// The decision request.
    into_decision_request => DecisionRequest(Box<DecisionRequest>),
    /// The decision channel.
    into_channel => Channel(DecisionChannelInfo),
    /// The decision channels.
    into_channels => Channels(Vec<DecisionChannelInfo>),
    /// The decision apply tool.
    into_apply_tool => ApplyTool(Box<DecisionApplyTool>),
    /// The decision apply tools.
    into_apply_tools => ApplyTools(Vec<DecisionApplyTool>),
    /// This host's standing acts.
    into_standing_acts => StandingActs(Box<StandingActList>),
    /// The changed standing act.
    into_standing_act => StandingAct(Box<StandingActWritten>),
    /// The act council's settings and switch.
    into_council => Council(Box<CouncilStatus>),
    /// The standing-act check.
    into_act_check => ActCheck(Box<orbit_config::ActAllowCheck>),
    /// The dashboard write and its record.
    into_screened => Screened(Box<ScreenedWrite>),
    /// The task.
    into_task => Task(Box<Task>),
    /// The created task's id.
    into_created => Created(String),
    /// The task pages.
    into_pages => Pages(TaskPages),
    /// The task row.
    into_row => Row(Box<RowRead>),
    /// The rendered task rows.
    into_rows => Rows(Vec<Value>),
    /// The task counts per complexity.
    into_completion => Completion(Vec<TaskCompletionByComplexity>),
}
