//! The crew-pool operations task code calls, implemented by `job` [ORB-17936].
//!
//! Task creation and re-rating draw a crew, provider-hold and provider-limit
//! admission narrow a task's candidates within the pools its admitting
//! pipeline captured, finding verification and triage draw an inspecting
//! crew, and backlog reads ask for a task's host-OS wait. `job` owns the
//! pools and the draw, and it also drives task writes, so a direct call from
//! here would close a cycle. This port is implemented by the run app and
//! bound in `app::port`.

use orbit_common::OrbitError;
use orbit_types::identity::{AutoEffortChoice, Crew};
use orbit_types::task::{
    CrewSource, ExecutorOsLimit, HostOs, Task, TaskComplexity, TaskHistoryEntry,
};
use orbit_types::workflow::CrewPurpose;
use serde_json::Value;
use std::collections::BTreeMap;

use crate::application::contracts::{
    AutoEffortSubject, CreationCrewAssignment, CrewCandidate, CrewPoolDraw, InspectionPool,
};

/// The crew pools an admitting pipeline captured, as task code names them.
pub(crate) type CrewPools = <crate::app::port::TaskJob<'static> as TaskCrewPoolPort>::CrewPools;

/// The crew-pool operations task code calls, implemented by `job`.
pub(crate) trait TaskCrewPoolPort {
    /// The crew pools an admitting pipeline captured. Task code passes them
    /// through without reading them; `job` owns their shape.
    type CrewPools;

    /// The crew a task is created or re-rated with: `explicit` verbatim,
    /// else the purpose pool its tags name, then its complexity pool, then
    /// the default crew; `None` when the workspace names no crew or every
    /// drawable member of the selected pool is provider-limited. `random`
    /// supplies the draw's tickets.
    fn creation_crew(
        &self,
        complexity: Option<TaskComplexity>,
        explicit: Option<&str>,
        tags: &[String],
        requires_labels: &[String],
        context_files: &[String],
        random: &mut dyn FnMut() -> Result<u64, OrbitError>,
    ) -> Result<Option<CreationCrewAssignment>, OrbitError>;

    /// A fresh ticket from the system RNG for a crew draw.
    fn random_crew_draw_ticket(&self) -> Result<u64, OrbitError>;

    /// The `<crew>@<effort>` a `<crew>@auto` member (`crew`, its
    /// `[crews.<name>]` entry) runs at for `subject`: its bands' choice, the
    /// exploration share's, or the subject's forced effort.
    fn auto_effort_crew_choice(&self, crew: &Crew, subject: &AutoEffortSubject)
    -> AutoEffortChoice;

    /// Reproducible tickets for a crew draw that must come out the same
    /// when it is retried, seeded by `seed`.
    fn seeded_crew_draw_tickets(
        &self,
        seed: String,
    ) -> Box<dyn FnMut() -> Result<u64, OrbitError> + 'static>;

    /// The enabled members of `complexity`'s captured pool, with the pool's
    /// provenance; `None` when the pool is unset or empty.
    fn complexity_pool_members(
        &self,
        complexity: Option<TaskComplexity>,
        pools: &Self::CrewPools,
    ) -> Result<Option<(Vec<CrewCandidate>, String)>, OrbitError>;

    /// `task`'s candidates before any provider failure hold: its validated
    /// pool assignment or explicit pin, else its complexity pool, else the
    /// default chain, with their provenance.
    fn crew_candidates_before_holds(
        &self,
        task: &Task,
        pools: &Self::CrewPools,
    ) -> Result<(Vec<CrewCandidate>, String), OrbitError>;

    /// The provenance `task`'s crew was assigned with: its recorded
    /// `crew_source`, else the latest assignment history entry naming its
    /// current crew; `None` for a task with no crew or no such evidence.
    fn recorded_crew_source(&self, task: &Task) -> Result<Option<CrewSource>, OrbitError>;

    /// `task` on a member of its pool the executor declaring `crews` and
    /// running on `os` can run, when its own crew cannot run there; `None`
    /// when it keeps its crew. The redraw a pull claim makes, with `seed`
    /// fixing the draw.
    fn executor_pool_redraw(
        &self,
        task: &Task,
        crews: &orbit_store::contract::AdmissionCrewCapability,
        os: Option<HostOs>,
        seed: &str,
    ) -> Result<Option<Task>, OrbitError>;

    /// The default crew for an inspection-requiring activity at `tier` when
    /// no pool from that tier upward can inspect.
    fn inspection_default_crew(&self, tier: TaskComplexity) -> Result<Crew, OrbitError>;

    /// The first pool from `tier` upward whose enabled members can inspect.
    fn inspection_pool(&self, tier: TaskComplexity) -> Result<Option<InspectionPool>, OrbitError>;

    /// Redraw `task`'s crew for a new `complexity`, returning the history
    /// entry to commit with the redrawn crew. Call under the task write lock;
    /// active or reserved deliveries keep their execution crew and provenance.
    fn rerated_crew(
        &self,
        task: &mut Task,
        complexity: Option<TaskComplexity>,
    ) -> Result<Option<TaskHistoryEntry>, OrbitError>;

    /// The crew pools captured for `input`'s run, or freshly captured pools.
    fn crew_pools_for_input(&self, input: &Value) -> Result<Self::CrewPools, OrbitError>;

    /// Draw one crew from `candidates` under `source` with `random` tickets.
    fn crew_pool_draw(
        &self,
        candidates: Vec<CrewCandidate>,
        source: &str,
        random: &mut dyn FnMut() -> Result<u64, OrbitError>,
    ) -> Result<CrewPoolDraw, OrbitError>;

    /// The enabled members of the purpose or type pool `task` was assigned
    /// from (`purpose:<purpose>` or `type:<type>/<tier>`).
    fn assigned_pool_candidates(
        &self,
        task: &Task,
    ) -> Result<Option<(Vec<CrewCandidate>, String)>, OrbitError>;

    /// The enabled members of `purpose`'s `workflow.purpose_crews` pool,
    /// with the draw's source. With `inspection`, only members whose provider
    /// inspects source natively and that hold a ticket are kept. `None` when
    /// no such member remains, so the fallback route applies.
    fn purpose_pool_members(
        &self,
        purpose: CrewPurpose,
        inspection: bool,
    ) -> Result<Option<(Vec<CrewCandidate>, String)>, OrbitError>;

    /// A claimed leaf's candidates for `task` before any provider failure
    /// hold, drawn from the owner's captured `pools`, with their provenance.
    fn claimed_leaf_candidates_before_holds(
        &self,
        task: &Task,
        pools: &Self::CrewPools,
    ) -> Result<(Vec<CrewCandidate>, String), OrbitError>;

    /// The host-OS wait `task` meets on this host under `limits`, judged
    /// over the same candidates `pools` give the draw; `None` when it can
    /// start here.
    fn host_os_wait_for_task(
        &self,
        task: &Task,
        pools: &Self::CrewPools,
        limits: &BTreeMap<String, ExecutorOsLimit>,
    ) -> Option<String>;
}
