//! Orbit host surface a builtin tool calls instead of respawning the CLI.

use orbit_common::OrbitError;
use orbit_common::governance::agents::AgentsVerb;
use orbit_common::governance::attention::AttentionVerb;
use orbit_common::governance::auto_task::AutoTaskVerb;
use orbit_common::governance::automation::AutomationVerb;
use orbit_common::governance::codebase::CodebaseVerb;
use orbit_common::governance::decision::DecisionVerb;
use orbit_common::governance::drain::DrainVerb;
use orbit_common::governance::experiment::ExperimentVerb;
use orbit_common::governance::friction::FrictionVerb;
use orbit_common::governance::notice::NoticeVerb;
use orbit_common::governance::operation::OperationVerb;
use orbit_common::governance::resident::ResidentVerb;
use orbit_common::governance::search::SearchVerb;
use orbit_common::governance::task::TaskVerb;
use orbit_common::governance::workflow::WorkflowVerb;
use orbit_common::governance::workspace_claim::WorkspaceClaimVerb;
use serde_json::Value;
use std::path::PathBuf;
use std::time::Instant;

/// Owner transport injected by composition. Implementations verify the
/// destination identity and never substitute an execution-host store.
pub trait OwnerCoordinator: Send + Sync {
    fn call(
        &self,
        name: &str,
        input: Value,
        session: orbit_types::tool::ToolSessionContext,
    ) -> Result<Value, OrbitError>;
}

/// A follower drain's transport to its owner, injected by composition
/// [ORB-13625].
///
/// It carries the distributed drain's own protocol — probe, pull, bind,
/// settle and receipt lookup — which a drain coordinator speaks before any
/// worker binding exists, so it cannot ride [`OwnerCoordinator`], whose every
/// call is a bound worker's. Implementations deliver to the destination the
/// host-qualified selector names and never answer from a local store.
pub trait DrainOwnerTransport: Send + Sync {
    /// Deliver `name` to the owner workspace `selector` names.
    fn call(&self, selector: &str, name: &str, input: Value) -> Result<Value, OrbitError>;

    /// Read the owner's drain probe within a caller-supplied absolute deadline.
    /// Implementations must close their delivery session on timeout.
    fn probe_before(
        &self,
        _selector: &str,
        _input: Value,
        _deadline: Instant,
    ) -> Result<Value, OrbitError> {
        Err(OrbitError::CapabilityRefused(
            "this owner route cannot run a bounded readiness probe".into(),
        ))
    }

    /// Read `orbit.task.show` from the owner workspace `selector` names.
    ///
    /// The drain protocol route carries only the drain's own rows, so a
    /// follower that must read a task — worktree GC deciding whether a
    /// claimed leaf's task has settled — asks over the owner's ordinary tool
    /// surface instead [ORB-13920].
    fn show_task(&self, selector: &str, input: Value) -> Result<Value, OrbitError>;

    /// The `machine_id` of the registered host whose task prefix is
    /// `prefix`, read from the host file; `None` when no host claims it
    /// [ORB-14449]. A transport without a host file knows no prefixes.
    fn task_prefix_host(&self, _prefix: &str) -> Result<Option<String>, OrbitError> {
        Ok(None)
    }

    /// Read `orbit.task.show` id-only from the host the id's prefix names.
    ///
    /// The call carries no selector; the destination resolves the id through
    /// its own task registry.
    fn show_task_by_id(&self, _input: Value) -> Result<Value, OrbitError> {
        Err(OrbitError::host_registry(
            orbit_common::HostRegistryCode::UnknownTaskPrefix,
            "this transport does not route task ids by prefix",
        ))
    }

    /// The coordinator a claimed leaf bound to this transport's owner routes
    /// its worker reads and writes through.
    fn worker_coordinator(&self) -> std::sync::Arc<dyn OwnerCoordinator>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrbitBuiltinAction {
    /// Auto-task verbs are registry data, like friction's.
    AutoTask(AutoTaskVerb),
    /// Read-only agent scorecard verbs.
    Agents(AgentsVerb),
    /// Read-only automation verbs: condition explain.
    Automation(AutomationVerb),
    /// Read-only codebase analytics verbs.
    Codebase(CodebaseVerb),
    /// Read-only operator attention feed.
    Attention(AttentionVerb),
    CommandExec,
    /// Human decision-request verbs.
    Decision(DecisionVerb),
    DesktopRead,
    DesktopAutomation,
    DesktopTaskSnapshot,
    DesktopTaskWrite,
    /// Distributed-drain verbs, including the historical task pull tool.
    Drain(DrainVerb),
    /// Experiment verbs: lifecycle writes and their reads.
    Experiment(ExperimentVerb),
    /// ADR-0209 bearing 1 [ORB-10358]: friction verbs are registry data, so one
    /// action variant carries the verb instead of one variant per verb.
    Friction(FrictionVerb),
    /// Set one configuration key for a resident with the `config` right.
    ConfigSet,
    PipelineInvoke,
    PipelineCancel,
    PipelineWait,
    /// Shared lexical search operation.
    Search(SearchVerb),
    /// Task verbs, one per task tool.
    Task(TaskVerb),
    /// Workflow-run verbs: ship, run reads and resume, and the auto-drain
    /// control.
    Workflow(WorkflowVerb),
    /// Workspace coordination-hold verbs.
    WorkspaceClaim(WorkspaceClaimVerb),
    /// Fleet notices held by the home workspace's owner.
    Notice(NoticeVerb),
    /// Resident mandates: authority grants and mandate reads.
    Resident(ResidentVerb),
    /// Capability-gap costs and evolution records.
    Evolution(orbit_common::governance::evolution::EvolutionVerb),
    /// Crew memory spaces: the run-bound show, write and propose.
    Memory(orbit_common::governance::memory::MemoryVerb),
}

impl OrbitBuiltinAction {
    /// The canonical tool name for this action.
    pub fn tool_name(self) -> &'static str {
        match self {
            OrbitBuiltinAction::CommandExec => "orbit.command.exec",
            OrbitBuiltinAction::DesktopRead => "orbit.desktop.read",
            OrbitBuiltinAction::DesktopAutomation => "orbit.desktop.automation",
            OrbitBuiltinAction::DesktopTaskSnapshot => "orbit.desktop.task.snapshot",
            OrbitBuiltinAction::DesktopTaskWrite => "orbit.desktop.task.write",
            OrbitBuiltinAction::ConfigSet => "orbit.config.set",
            OrbitBuiltinAction::PipelineInvoke => "orbit.pipeline.invoke",
            OrbitBuiltinAction::PipelineCancel => "orbit.pipeline.cancel",
            OrbitBuiltinAction::PipelineWait => "orbit.pipeline.wait",
            OrbitBuiltinAction::AutoTask(verb) => verb.tool_name(),
            OrbitBuiltinAction::Agents(verb) => verb.tool_name(),
            OrbitBuiltinAction::Automation(verb) => verb.tool_name(),
            OrbitBuiltinAction::Attention(verb) => verb.tool_name(),
            OrbitBuiltinAction::Codebase(verb) => verb.tool_name(),
            OrbitBuiltinAction::Decision(verb) => verb.tool_name(),
            OrbitBuiltinAction::Drain(verb) => verb.tool_name(),
            OrbitBuiltinAction::Evolution(verb) => verb.tool_name(),
            OrbitBuiltinAction::Memory(verb) => verb.tool_name(),
            OrbitBuiltinAction::Experiment(verb) => verb.tool_name(),
            OrbitBuiltinAction::Friction(verb) => verb.tool_name(),
            OrbitBuiltinAction::Search(verb) => verb.tool_name(),
            OrbitBuiltinAction::Task(verb) => verb.tool_name(),
            OrbitBuiltinAction::Workflow(verb) => verb.tool_name(),
            OrbitBuiltinAction::WorkspaceClaim(verb) => verb.tool_name(),
            OrbitBuiltinAction::Notice(verb) => verb.tool_name(),
            OrbitBuiltinAction::Resident(verb) => verb.tool_name(),
        }
    }
}

impl From<DecisionVerb> for OrbitBuiltinAction {
    fn from(verb: DecisionVerb) -> Self {
        Self::Decision(verb)
    }
}

impl From<ExperimentVerb> for OrbitBuiltinAction {
    fn from(verb: ExperimentVerb) -> Self {
        Self::Experiment(verb)
    }
}

impl From<CodebaseVerb> for OrbitBuiltinAction {
    fn from(verb: CodebaseVerb) -> Self {
        Self::Codebase(verb)
    }
}

impl From<AutomationVerb> for OrbitBuiltinAction {
    fn from(verb: AutomationVerb) -> Self {
        Self::Automation(verb)
    }
}

impl From<AgentsVerb> for OrbitBuiltinAction {
    fn from(verb: AgentsVerb) -> Self {
        Self::Agents(verb)
    }
}

impl From<DrainVerb> for OrbitBuiltinAction {
    fn from(verb: DrainVerb) -> Self {
        Self::Drain(verb)
    }
}

impl From<ResidentVerb> for OrbitBuiltinAction {
    fn from(verb: ResidentVerb) -> Self {
        Self::Resident(verb)
    }
}

impl From<NoticeVerb> for OrbitBuiltinAction {
    fn from(verb: NoticeVerb) -> Self {
        Self::Notice(verb)
    }
}

impl From<WorkspaceClaimVerb> for OrbitBuiltinAction {
    fn from(verb: WorkspaceClaimVerb) -> Self {
        Self::WorkspaceClaim(verb)
    }
}

impl From<AutoTaskVerb> for OrbitBuiltinAction {
    fn from(verb: AutoTaskVerb) -> Self {
        Self::AutoTask(verb)
    }
}

impl From<TaskVerb> for OrbitBuiltinAction {
    fn from(verb: TaskVerb) -> Self {
        Self::Task(verb)
    }
}

impl From<FrictionVerb> for OrbitBuiltinAction {
    fn from(verb: FrictionVerb) -> Self {
        Self::Friction(verb)
    }
}

impl From<WorkflowVerb> for OrbitBuiltinAction {
    fn from(verb: WorkflowVerb) -> Self {
        Self::Workflow(verb)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OrbitTaskScope {
    pub orbit_root: Option<PathBuf>,
    pub task_id: Option<String>,
    pub run_id: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ReservationOwnerContext {
    pub owner_run_id: String,
    pub owner_metadata: Option<orbit_types::task::ReservationOwnerMetadata>,
}

pub trait OrbitToolHost: Send + Sync {
    /// Prepare a versioned operation before shape validation: check wire
    /// compatibility and apply historical wire defaults.
    /// An incompatible protocol must be reported before a new request shape
    /// can hide it as invalid input. Hosts without such a protocol do nothing.
    fn prepare_operation_input(
        &self,
        _action: OrbitBuiltinAction,
        _input: &mut Value,
    ) -> Result<(), OrbitError> {
        Ok(())
    }

    fn execute(
        &self,
        action: OrbitBuiltinAction,
        input: Value,
        agent: Option<String>,
        model: Option<String>,
        reservation_owner: Option<ReservationOwnerContext>,
    ) -> Result<Value, OrbitError>;

    /// Execute with an actor asserted by the in-process host rather than tool
    /// input. Implementations that do not distinguish trust reuse `execute`.
    fn execute_with_trusted_actor(
        &self,
        action: OrbitBuiltinAction,
        input: Value,
        actor_label: String,
        reservation_owner: Option<ReservationOwnerContext>,
    ) -> Result<Value, OrbitError> {
        self.execute(action, input, None, Some(actor_label), reservation_owner)
    }

    /// Record that a call to `tool_name` carried input fields its operation
    /// does not declare, one audit row per field. `actor` is the caller's
    /// resolved attribution, when it has one. Hosts without an audit store
    /// record nothing.
    fn record_unknown_input_fields(
        &self,
        _tool_name: &str,
        _fields: &[String],
        _actor: Option<&str>,
    ) -> Result<(), OrbitError> {
        Ok(())
    }

    /// Run one callback a plugin backend's child forwarded over its host
    /// route (`plugin::is_host_routed_callback_tool`), through the same audited
    /// dispatch a callback the child ran itself would take.
    ///
    /// The route calls this with the child's callback session resolved for
    /// the current thread, so the dispatch derives the caller from that
    /// session. Implementations must not add authority of their own: the
    /// spawning caller's capabilities are not the callback's. Hosts without a
    /// workspace runtime refuse.
    fn execute_host_routed_callback(&self, tool: &str, _input: Value) -> Result<Value, OrbitError> {
        Err(OrbitError::PolicyDenied(format!(
            "this host cannot answer '{tool}' for a plugin backend"
        )))
    }

    fn task_scope(&self) -> OrbitTaskScope;

    /// Whether this host's active run is a live resident cycle permitted to
    /// observe drain readiness (`orbit.workflow.auto` action `status`).
    fn allows_resident_drain_status(&self) -> bool {
        false
    }
}

impl From<SearchVerb> for OrbitBuiltinAction {
    fn from(verb: SearchVerb) -> Self {
        Self::Search(verb)
    }
}

impl From<orbit_common::governance::evolution::EvolutionVerb> for OrbitBuiltinAction {
    fn from(verb: orbit_common::governance::evolution::EvolutionVerb) -> Self {
        Self::Evolution(verb)
    }
}

impl From<AttentionVerb> for OrbitBuiltinAction {
    fn from(verb: AttentionVerb) -> Self {
        Self::Attention(verb)
    }
}

impl From<orbit_common::governance::memory::MemoryVerb> for OrbitBuiltinAction {
    fn from(verb: orbit_common::governance::memory::MemoryVerb) -> Self {
        Self::Memory(verb)
    }
}
