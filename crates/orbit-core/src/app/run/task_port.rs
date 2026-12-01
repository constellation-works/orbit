//! Job dispatch's side of the task-owned job port [ORB-17936].

use std::collections::{BTreeMap, HashMap};

use orbit_common::OrbitError;
use orbit_common::governance::operation::OperationInput;
use orbit_store::contract::JobRunQuery;
use orbit_tools::ReservationOwnerContext;
use orbit_types::identity::{AutoEffortChoice, Crew};
use orbit_types::task::{
    CrewSource, DecisionRequest, ExecutorOsLimit, HostOs, Task, TaskComplexity, TaskHistoryEntry,
};
use orbit_types::workflow::{
    self, CrewPurpose, HostValidationGates, JobRun, JobRunTrigger, PipelineState,
    RunDeliveryObservation, ShipMode, SourceRepairBinding,
};
use serde_json::{Map, Value, json};

use super::delivery::{PrForgeCheck, tags_route_through_pr_pipeline};
use super::pilot_submit::{
    check_decision_task_pilot, check_explicit_task_pilot, submit_explicit_task_pilot_in_mode,
};
use super::{DeliveryRecoveryAuthority, submit_delivery_recovery};
use crate::OrbitRuntime;
use crate::app::run::{PipelineSubmission, ROUTINE_DISPATCH_ORBIT_DIR_FIELD};
use crate::app::run::{RunOwnerLiveness, run_owner_liveness, running_run_has_verified_owner};
use crate::app::task::pilot::{PilotRequestMode, TaskPilotSubmission, TaskPilotSubmitError};
use crate::app::task::{
    DeliveryCompletion, NativePublicationIdentity, TaskJobPort, TaskPageRunReads, TaskRow,
    ToolCaller,
};
use crate::application::contracts::{
    AutoEffortSubject, ConflictSourceRepairRoute, CreationCrewAssignment, CrewCandidate,
    CrewPoolDraw, InspectionPool, OwnerSourceIdentityRefusal, RetryKey,
};
use crate::unit::crew_pool::{
    self, CapturedCrewPools, PoolHost, random_crew_ticket, seeded_crew_ticket,
};

/// Why a managed run cannot resume a delivery, and what can.
const RESUME_DELIVERY_REFUSAL: &str = concat!(
    "managed runs cannot resume deliveries; an operator runs ",
    "`orbit tool run orbit.task.resume_delivery`, or a resident cycle holding `recover` calls it",
);

/// Run's implementation of the task-owned job port.
pub(crate) struct TaskPort<'a>(pub(crate) &'a OrbitRuntime);

impl TaskJobPort for TaskPort<'_> {
    fn delivery_completion(&self, task_id: &str) -> Result<DeliveryCompletion, OrbitError> {
        let Some(run) = crate::app::run::newest_single_task_delivery_run(self.0, task_id)? else {
            return Ok(DeliveryCompletion::NotAuthorized);
        };
        let authorized = run
            .input
            .as_ref()
            .and_then(|input| input.get("completion"))
            .and_then(Value::as_str)
            == Some("done");
        let mut needs_passed_check = false;
        let eligible = match run.state {
            workflow::JobRunState::Pending
            | workflow::JobRunState::Running
            | workflow::JobRunState::Retrying => return Ok(DeliveryCompletion::Live),
            workflow::JobRunState::Success => true,
            workflow::JobRunState::Held => {
                let refusal = self
                    .0
                    .stores()
                    .jobs()
                    .get_job_run(&run.run_id)?
                    .as_ref()
                    .and_then(crate::app::run::held_refusal);
                // [ORB-26389] A held run never merges on the hold's own
                // missing evidence: a later read must show a required check
                // passed on the head, not merely none failed or pending. A
                // head whose required checks have not started (or a repository
                // whose read reports none required) reads as no blocker at
                // all, which merged a held pull request before its CI ran.
                needs_passed_check = true;
                refusal.is_some_and(crate::app::run::handed_back_hold)
            }
            _ => false,
        };
        Ok(match (authorized, eligible) {
            (true, true) => DeliveryCompletion::Authorized {
                run_id: run.run_id,
                needs_passed_check,
            },
            (true, false) => DeliveryCompletion::Stopped,
            (false, _) => DeliveryCompletion::NotAuthorized,
        })
    }

    fn is_forecast_delivery_run(&self, run: &JobRun) -> bool {
        !matches!(
            run.job_id.as_str(),
            workflow::TASK_AUTO_PIPELINE_JOB
                | workflow::TASK_GATE_PIPELINE_JOB
                | workflow::WORKSPACE_AUTO_PIPELINE_JOB
                | workflow::WORKSPACE_PULL_PIPELINE_JOB
        ) && (workflow::is_delivery_leaf_job(&run.job_id)
            || run
                .input
                .as_ref()
                .and_then(|input| input.get("review"))
                .is_some())
    }

    fn forecast_task_delivery_mode(&self, task: &Task) -> Result<Option<ShipMode>, OrbitError> {
        let route = crate::app::run::resolve_delivery_route(
            self.0,
            std::slice::from_ref(task),
            self.0.automatic_delivery_ship_mode(),
        )?;
        Ok(match route.job_name.as_str() {
            workflow::TASK_PR_PIPELINE_JOB => Some(ShipMode::Pr),
            workflow::TASK_LOCAL_PIPELINE_JOB => Some(ShipMode::Local),
            _ => None,
        })
    }

    fn task_tool_availability_refusal(
        &self,
        tool_name: &str,
    ) -> Result<Option<String>, OrbitError> {
        super::granted_tool_refusal(self.0, tool_name)
    }

    fn implementer_activity_name(&self) -> &'static str {
        super::IMPLEMENTING_ACTIVITY
    }

    fn required_tool_implementer_disallow_list(&self) -> Result<Option<Vec<String>>, OrbitError> {
        super::implementing_activity_disallow_list(self.0)
    }

    fn unliftable_implementer_requirement(
        &self,
        disallow_list: &[String],
        tool_name: &str,
    ) -> Option<String> {
        super::unliftable_required_tool_error(
            super::IMPLEMENTING_ACTIVITY,
            disallow_list,
            tool_name,
        )
    }

    type CrewPools = CapturedCrewPools;
    type PrForge = PrForgeCheck;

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
            self.0,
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
        crew_pool::resolve_auto_effort(self.0, crew, Some(subject))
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
        crew_pool::complexity_pool_candidates(self.0, complexity, pools, PoolHost::Executing)
    }

    fn crew_candidates_before_holds(
        &self,
        task: &Task,
        pools: &CapturedCrewPools,
    ) -> Result<(Vec<CrewCandidate>, String), OrbitError> {
        crew_pool::unheld_task_crew_candidates(self.0, task, pools, PoolHost::Executing)
    }

    fn recorded_crew_source(&self, task: &Task) -> Result<Option<CrewSource>, OrbitError> {
        crew_pool::task_crew_source(self.0, task)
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

    fn unbound_publication(&self, task: &Task) -> Result<bool, OrbitError> {
        crate::app::run::unbound_publication_on_record_with(self.0, task, None)
    }

    fn observe_unbound_publication(
        &self,
        task: &Task,
        history: &[TaskHistoryEntry],
    ) -> Result<bool, OrbitError> {
        crate::app::run::unbound_publication_on_record_with(self.0, task, Some(history))
    }

    fn check_failure_handoff_requeue(&self, task: &Task) -> Result<(), OrbitError> {
        crate::app::run::failure_handoff_local_gate(self.0, task).map(|_| ())
    }

    fn check_escalated_publication_requeue(&self, task: &Task) -> Result<(), OrbitError> {
        crate::app::run::escalated_publication_local_gate(self.0, task).map(|_| ())
    }

    fn held_forge_observation_resume(&self, task: &Task) -> Result<Option<String>, OrbitError> {
        crate::app::run::held_forge_observation_source(self.0, task)
    }

    fn candidate_validation_gates(&self) -> HostValidationGates {
        crate::app::run::host_validation_gates(self.0)
    }

    fn pr_route_lacks_forge(&self, forge: &PrForgeCheck, tags: &[String], mode: ShipMode) -> bool {
        tags_route_through_pr_pipeline(tags, mode) && forge.require(self.0).is_err()
    }

    fn submit_routine_run(
        &self,
        job_name: &str,
        mut input: Value,
        actor: &str,
        retry_key: Option<RetryKey<'_>>,
        trigger: JobRunTrigger,
    ) -> Result<String, OrbitError> {
        input[ROUTINE_DISPATCH_ORBIT_DIR_FIELD] = json!(self.0.shared_root().to_string_lossy());
        let submission = PipelineSubmission {
            retry_key,
            trigger,
            ..PipelineSubmission::catalog(job_name, input, Some(actor))
        };
        crate::app::run::submit_keyed_pipeline_run(self.0, submission)
            .map(|(result, _)| result.run_id)
    }

    fn observed_job_run(&self, run_id: &str) -> Result<JobRun, OrbitError> {
        crate::app::run::show_job_run_observed(self.0, run_id)
    }

    fn run_owner_verified(&self, run: &JobRun) -> bool {
        running_run_has_verified_owner(run)
    }

    fn run_owner_stopped(&self, run: &JobRun) -> bool {
        run_owner_liveness(run) == RunOwnerLiveness::Stopped
    }

    fn stored_job_run(&self, run_id: &str) -> Result<Option<JobRun>, OrbitError> {
        crate::app::run::get_job_run_backend(self.0, run_id)
    }

    fn stored_run_state(&self, run_id: &str) -> Result<Option<PipelineState>, OrbitError> {
        crate::app::run::read_run_state(self.0, run_id)
    }

    fn published_owner_preservation(
        &self,
        task: &Task,
        run_id: &str,
    ) -> Result<Option<TaskHistoryEntry>, OrbitError> {
        crate::app::run::published_owner_requeue_record(self.0, task, run_id)
    }

    fn published_requeue_identity_refusal(
        &self,
        task: &Task,
        run_id: &str,
    ) -> Result<Option<OwnerSourceIdentityRefusal>, OrbitError> {
        crate::app::run::published_owner_requeue_refusal(self.0, task, run_id)
    }

    fn failure_handoff_preservation(
        &self,
        task: &Task,
    ) -> Result<(TaskHistoryEntry, SourceRepairBinding), OrbitError> {
        crate::app::run::failure_handoff_requeue_record_with(self.0, task, None, false)
    }

    fn observe_failure_handoff_preservation(
        &self,
        task: &Task,
        history: &[TaskHistoryEntry],
    ) -> Result<(TaskHistoryEntry, SourceRepairBinding), OrbitError> {
        crate::app::run::failure_handoff_requeue_record_with(self.0, task, Some(history), true)
    }

    fn escalated_publication_preservation(
        &self,
        task: &Task,
    ) -> Result<(TaskHistoryEntry, SourceRepairBinding), OrbitError> {
        crate::app::run::escalated_publication_requeue_record_with(self.0, task, None, false)
    }

    fn observe_escalated_publication_preservation(
        &self,
        task: &Task,
        history: &[TaskHistoryEntry],
    ) -> Result<(TaskHistoryEntry, SourceRepairBinding), OrbitError> {
        crate::app::run::escalated_publication_requeue_record_with(
            self.0,
            task,
            Some(history),
            true,
        )
    }

    fn conflict_source_repair_route(
        &self,
        task: &Task,
    ) -> Result<ConflictSourceRepairRoute, OrbitError> {
        crate::app::run::pipeline_conflict_source_repair_route(self.0, task)
    }

    fn preservation_append(
        &self,
        task: &Task,
        entry: TaskHistoryEntry,
    ) -> Result<Option<TaskHistoryEntry>, OrbitError> {
        crate::app::run::preservation_to_append_with(self.0, task, entry, None)
    }

    fn observe_preservation_append(
        &self,
        task: &Task,
        entry: TaskHistoryEntry,
        history: &[TaskHistoryEntry],
    ) -> Result<Option<TaskHistoryEntry>, OrbitError> {
        crate::app::run::preservation_to_append_with(self.0, task, entry, Some(history))
    }

    fn inspection_default_crew(&self, tier: TaskComplexity) -> Result<Crew, OrbitError> {
        crew_pool::inspection_capable_default_crew(self.0, tier)
    }

    fn inspection_pool(&self, tier: TaskComplexity) -> Result<Option<InspectionPool>, OrbitError> {
        crew_pool::inspection_capable_pool(self.0, tier)
    }

    fn rerated_crew(
        &self,
        task: &mut Task,
        complexity: Option<TaskComplexity>,
    ) -> Result<Option<TaskHistoryEntry>, OrbitError> {
        crew_pool::rerate_task_crew(self.0, task, complexity)
    }

    fn crew_pools_for_input(&self, input: &Value) -> Result<CapturedCrewPools, OrbitError> {
        crew_pool::auto_crew_pools_for_input(self.0, input)
    }

    fn crew_pool_draw(
        &self,
        candidates: Vec<CrewCandidate>,
        source: &str,
        random: &mut dyn FnMut() -> Result<u64, OrbitError>,
    ) -> Result<CrewPoolDraw, OrbitError> {
        crew_pool::draw_crew_pool(self.0, candidates, source, &mut || random())
    }

    fn assigned_pool_candidates(
        &self,
        task: &Task,
    ) -> Result<Option<(Vec<CrewCandidate>, String)>, OrbitError> {
        match crew_pool::purpose_assignment_candidates(self.0, task)? {
            Some(pool) => Ok(Some(pool)),
            None => crew_pool::type_assignment_candidates(self.0, task),
        }
    }

    fn delivery_observation(
        &self,
        task_id: &str,
        run_id: Option<&str>,
    ) -> Result<RunDeliveryObservation, OrbitError> {
        crate::app::run::observe_task_delivery(self.0, task_id, run_id)
    }

    fn answer_script_grant_decision(
        &self,
        request: &DecisionRequest,
        answer_id: &str,
        actor_label: &str,
        via: &str,
    ) -> Result<(), OrbitError> {
        crate::app::run::apply_script_grant_answer(self.0, request, answer_id, actor_label, via)
    }

    fn reserve_task_locks(
        &self,
        input: Value,
        agent: Option<String>,
        model: Option<String>,
        reservation_owner: Option<ReservationOwnerContext>,
    ) -> Result<Value, OrbitError> {
        super::reserve_task_locks(self.0, input, agent, model, reservation_owner)
    }

    fn resume_delivery(
        &self,
        caller: ToolCaller<'_>,
        input: &OperationInput,
        resident_action_key: Option<&str>,
        managed_agent: bool,
    ) -> Result<(Value, Option<String>), OrbitError> {
        let runtime = self.0;
        let id = input.required_string("id")?;
        let run_id = input.required_string("run_id")?;
        let diagnosis = input.required_string("diagnosis")?;
        let response = if let Some(key) = resident_action_key {
            let actor = orbit_types::identity::require_canonical_agent_family(
                caller.agent.as_deref(),
                caller.model.as_deref(),
            )?
            .ok_or_else(|| {
                OrbitError::CapabilityDenied(
                    "delivery recovery requires the cycle run's agent identity".into(),
                )
            })?;
            submit_delivery_recovery(
                runtime,
                &id,
                &run_id,
                &diagnosis,
                DeliveryRecoveryAuthority::Resident {
                    action_key: key,
                    actor: &actor,
                },
            )?
        } else {
            // Without a resident cycle only an operator holding the
            // override may resume; a managed run is refused even when
            // its session was elevated.
            if managed_agent {
                return Err(OrbitError::CapabilityDenied(RESUME_DELIVERY_REFUSAL.into()));
            }
            let authority = runtime
                .admit_operator_operation("orbit.task.resume_delivery", caller.session_context)?;
            let actor = authority
                .remote_caller_machine_id
                .clone()
                .map_or_else(|| runtime.actor().resolve_write_label(None, None), Ok)?;
            submit_delivery_recovery(
                runtime,
                &id,
                &run_id,
                &diagnosis,
                DeliveryRecoveryAuthority::Operator {
                    actor: &actor,
                    provenance: &authority.provenance.to_string(),
                },
            )?
        };
        Ok((response, Some(id)))
    }

    fn explicit_pilot_preflight(&self, task_id: &str) -> Result<(), TaskPilotSubmitError> {
        check_explicit_task_pilot(self.0, task_id)
    }

    fn decision_pilot_preflight(&self, task_id: &str) -> Result<(), String> {
        check_decision_task_pilot(self.0, task_id).map_err(|error| error.to_string())
    }

    fn request_explicit_task_pilot(
        &self,
        task_id: &str,
        actor: Option<&str>,
        trigger: JobRunTrigger,
        mode: PilotRequestMode,
    ) -> Result<TaskPilotSubmission, TaskPilotSubmitError> {
        submit_explicit_task_pilot_in_mode(self.0, task_id, actor, trigger, mode)
    }

    fn native_publication_identity(
        &self,
        task: &Task,
    ) -> Result<NativePublicationIdentity, OrbitError> {
        crate::app::run::desktop_native_publication_proof(self.0, task).map(Into::into)
    }

    fn stopped_publication_identity(
        &self,
        task: &Task,
    ) -> Result<Option<NativePublicationIdentity>, OrbitError> {
        Ok(crate::app::run::stopped_native_settlement_proof(self.0, task)?.map(Into::into))
    }

    fn preserved_owner_settlement_pr(&self, task: &Task) -> Result<Option<u64>, OrbitError> {
        Ok(crate::app::run::published_resume(self.0, task)?
            .filter(|resume| task.job_run_id.as_deref() == Some(resume.source_run_id.as_str()))
            .and_then(|resume| resume.pull_request)
            .and_then(|number| number.parse().ok()))
    }

    fn current_publication_run_digest(
        &self,
        task: &Task,
    ) -> Result<Option<blake3::Hash>, OrbitError> {
        let Some(run_id) = task.job_run_id.as_deref() else {
            return Ok(None);
        };
        let jobs = self.0.stores().jobs();
        let Some(run) = jobs.get_job_run(run_id)? else {
            return Ok(None);
        };
        // One indexed row per delivery job, including stopped successors
        // whose submission never changed the task's run binding.
        for job in workflow::DELIVERY_LEAF_JOBS {
            let newest = jobs.list_job_runs_filtered(&JobRunQuery {
                job_id: Some((*job).to_string()),
                task_id: Some(task.id.clone()),
                created_since: Some(run.created_at),
                limit: Some(1),
                include_steps: false,
                ..Default::default()
            })?;
            if (*job == workflow::TASK_PR_PIPELINE_JOB && newest.is_empty())
                || newest.first().is_some_and(|latest| latest.run_id != run_id)
            {
                return Ok(None);
            }
        }
        let Some(state) = crate::app::run::read_run_state_json(self.0, run_id)? else {
            return Ok(None);
        };
        let mut digest = blake3::Hasher::new();
        let run = serde_json::to_vec(&run).map_err(|error| {
            OrbitError::Store(format!("could not encode publication run: {error}"))
        })?;
        digest.update(&run);
        digest.update(state.as_bytes());
        Ok(Some(digest.finalize()))
    }

    fn purpose_pool_members(
        &self,
        purpose: CrewPurpose,
        inspection: bool,
    ) -> Result<Option<(Vec<CrewCandidate>, String)>, OrbitError> {
        crew_pool::purpose_pool_candidates(self.0, purpose, inspection)
    }

    fn resume_failed_run(
        &self,
        source_run_id: &str,
        actor: Option<&str>,
        claim_token: Option<&str>,
    ) -> Result<String, OrbitError> {
        crate::app::run::submit_resume_run(self.0, source_run_id, actor, claim_token)
            .map(|invoke| invoke.run_id)
    }

    fn live_pilot_run(&self, task_id: &str) -> Result<Option<String>, OrbitError> {
        crate::app::run::live_task_pilot_run(self.0, task_id)
    }

    fn claimed_leaf_candidates_before_holds(
        &self,
        task: &Task,
        pools: &CapturedCrewPools,
    ) -> Result<(Vec<CrewCandidate>, String), OrbitError> {
        crew_pool::unheld_claimed_leaf_crew_candidates(self.0, task, pools)
    }

    fn stored_run_states_exact(
        &self,
        run_ids: &[String],
    ) -> Result<HashMap<String, Option<PipelineState>>, OrbitError> {
        crate::app::run::read_run_states_exact(self.0, run_ids)
    }

    fn task_page_run_reads(&self, rows: &[TaskRow]) -> Result<TaskPageRunReads, OrbitError> {
        Ok(TaskPageRunReads {
            delivery_attention: super::delivery_attention_map(self.0, rows.iter())?,
            run_branches: super::local_run_branches(self.0, rows.iter()),
        })
    }

    fn attach_task_run_detail(
        &self,
        row: &TaskRow,
        detail: &mut Map<String, Value>,
    ) -> Result<(), OrbitError> {
        if let Some(triage) = super::escalation_triage_eligibility_json(self.0, row)? {
            detail.insert("escalation_triage".to_string(), triage);
        }
        // Detail-only: the stage reads the run and its audit trail, which
        // list rows never pay for.
        if let Some(stage) = super::job_run_stage(self.0, row)? {
            detail.insert("job_run_stage".to_string(), stage);
        }
        if let Some(worktree) = super::job_run_worktree(self.0, row)? {
            detail.insert("job_run_worktree".to_string(), worktree);
        }
        Ok(())
    }

    fn attach_why_stuck(
        &self,
        row: &TaskRow,
        detail: &mut Map<String, Value>,
    ) -> Result<(), OrbitError> {
        super::why_stuck::attach_why_stuck(self.0, row, detail)
    }

    fn task_row_delivery_attention(&self, row: &TaskRow) -> Result<Option<Value>, OrbitError> {
        crate::app::run::delivery_attention(self.0, row)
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
