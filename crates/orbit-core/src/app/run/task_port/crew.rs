//! Job dispatch's side of the task-owned crew-pool port [ORB-17936].

use orbit_common::OrbitError;
use orbit_types::identity::{AutoEffortChoice, Crew};
use orbit_types::task::{
    CrewSource, ExecutorOsLimit, HostOs, Task, TaskComplexity, TaskHistoryEntry,
};
use orbit_types::workflow::CrewPurpose;
use serde_json::Value;
use std::collections::BTreeMap;

use super::TaskPort;
use crate::app::task::TaskCrewPoolPort;
use crate::app::task::{
    AutoEffortSubject, CreationCrewAssignment, CrewCandidate, CrewPoolDraw, InspectionPool,
};
use crate::unit::crew_pool::{
    self, CapturedCrewPools, PoolHost, random_crew_ticket, seeded_crew_ticket,
};

impl TaskCrewPoolPort for TaskPort<'_> {
    type CrewPools = CapturedCrewPools;

    fn creation_crew(
        &self,
        complexity: Option<TaskComplexity>,
        explicit: Option<&str>,
        tags: &[String],
        requires_labels: &[String],
        context_files: &[String],
        mut random: &mut dyn FnMut() -> Result<u64, OrbitError>,
    ) -> Result<Option<CreationCrewAssignment>, OrbitError> {
        crew_pool::creation_crew_assignment(
            self.0.host(),
            complexity,
            explicit,
            tags,
            requires_labels,
            context_files,
            &mut random,
        )
    }

    fn random_crew_draw_ticket(&self) -> Result<u64, OrbitError> {
        random_crew_ticket()
    }

    fn auto_effort_crew_choice(
        &self,
        crew: &Crew,
        subject: &AutoEffortSubject,
    ) -> AutoEffortChoice {
        crew_pool::resolve_auto_effort(self.0.host(), crew, Some(subject))
    }

    fn seeded_crew_draw_tickets(
        &self,
        seed: String,
    ) -> Box<dyn FnMut() -> Result<u64, OrbitError> + 'static> {
        Box::new(seeded_crew_ticket(seed))
    }

    fn complexity_pool_members(
        &self,
        complexity: Option<TaskComplexity>,
        pools: &CapturedCrewPools,
    ) -> Result<Option<(Vec<CrewCandidate>, String)>, OrbitError> {
        crew_pool::complexity_pool_candidates(self.0.host(), complexity, pools, PoolHost::Executing)
    }

    fn crew_candidates_before_holds(
        &self,
        task: &Task,
        pools: &CapturedCrewPools,
    ) -> Result<(Vec<CrewCandidate>, String), OrbitError> {
        crew_pool::unheld_task_crew_candidates(self.0, task, pools, PoolHost::Executing)
    }

    fn recorded_crew_source(&self, task: &Task) -> Result<Option<CrewSource>, OrbitError> {
        crew_pool::task_crew_source(self.0.stored(), task)
    }

    fn executor_pool_redraw(
        &self,
        task: &Task,
        crews: &orbit_store::contract::AdmissionCrewCapability,
        os: Option<HostOs>,
        seed: &str,
    ) -> Result<Option<Task>, OrbitError> {
        crew_pool::redraw_unrunnable_pool_crew(self.0, task, crews, os, seed)
    }

    fn inspection_default_crew(&self, tier: TaskComplexity) -> Result<Crew, OrbitError> {
        crew_pool::inspection_capable_default_crew(self.0.host(), tier)
    }

    fn inspection_pool(&self, tier: TaskComplexity) -> Result<Option<InspectionPool>, OrbitError> {
        crew_pool::inspection_capable_pool(self.0.host(), tier)
    }

    fn rerated_crew(
        &self,
        task: &mut Task,
        complexity: Option<TaskComplexity>,
    ) -> Result<Option<TaskHistoryEntry>, OrbitError> {
        crew_pool::rerate_task_crew(self.0.host(), task, complexity)
    }

    fn crew_pools_for_input(&self, input: &Value) -> Result<CapturedCrewPools, OrbitError> {
        crew_pool::auto_crew_pools_for_input(self.0.host(), input)
    }

    fn crew_pool_draw(
        &self,
        candidates: Vec<CrewCandidate>,
        source: &str,
        random: &mut dyn FnMut() -> Result<u64, OrbitError>,
    ) -> Result<CrewPoolDraw, OrbitError> {
        crew_pool::draw_crew_pool(self.0.host(), candidates, source, &mut || random())
    }

    fn assigned_pool_candidates(
        &self,
        task: &Task,
    ) -> Result<Option<(Vec<CrewCandidate>, String)>, OrbitError> {
        match crew_pool::purpose_assignment_candidates(self.0.host(), task)? {
            Some(pool) => Ok(Some(pool)),
            None => crew_pool::type_assignment_candidates(self.0.host(), task),
        }
    }

    fn purpose_pool_members(
        &self,
        purpose: CrewPurpose,
        inspection: bool,
    ) -> Result<Option<(Vec<CrewCandidate>, String)>, OrbitError> {
        crew_pool::purpose_pool_candidates(self.0.host(), purpose, inspection)
    }

    fn claimed_leaf_candidates_before_holds(
        &self,
        task: &Task,
        pools: &CapturedCrewPools,
    ) -> Result<(Vec<CrewCandidate>, String), OrbitError> {
        crew_pool::unheld_claimed_leaf_crew_candidates(self.0, task, pools)
    }

    fn host_os_wait_for_task(
        &self,
        task: &Task,
        pools: &CapturedCrewPools,
        limits: &BTreeMap<String, ExecutorOsLimit>,
    ) -> Option<String> {
        crew_pool::task_host_os_wait(self.0, task, pools, limits)
    }
}
