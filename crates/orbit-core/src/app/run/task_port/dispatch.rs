//! Job dispatch's side of the task-owned dispatch port [ORB-17936].

use orbit_common::OrbitError;
use orbit_common::governance::operation::OperationInput;
use orbit_tools::ReservationOwnerContext;
use orbit_types::task::DecisionRequest;
use orbit_types::workflow::{HostValidationGates, JobRunTrigger, ShipMode};
use serde_json::{Value, json};

use super::TaskPort;
use crate::app::run::IMPLEMENTING_ACTIVITY;
use crate::app::run::apply_script_grant_answer;
use crate::app::run::check_free_form_act;
use crate::app::run::check_script_act;
use crate::app::run::delivery::{PrForgeCheck, tags_route_through_pr_pipeline};
use crate::app::run::free_form_act_card;
use crate::app::run::free_form_checkout_git;
use crate::app::run::free_form_cwd_in_own_checkout;
use crate::app::run::granted_tool_refusal;
use crate::app::run::host_validation_gates;
use crate::app::run::implementing_activity_disallow_list;
use crate::app::run::live_task_pilot_run;
use crate::app::run::pilot_submit::{
    check_decision_task_pilot, check_explicit_task_pilot, submit_explicit_task_pilot_in_mode,
};
use crate::app::run::pipeline::submit_shipped_keyed_run;
use crate::app::run::prepare_free_form_act;
use crate::app::run::prepare_script_act;
use crate::app::run::record::cancel_job_run_for_task_close;
use crate::app::run::reserve_task_locks;
use crate::app::run::script_act_card;
use crate::app::run::submit_keyed_pipeline_run;
use crate::app::run::submit_resume_run;
use crate::app::run::unliftable_required_tool_error;
use crate::app::run::{DeliveryRecoveryAuthority, submit_delivery_recovery};
use crate::app::run::{PipelineSubmission, ROUTINE_DISPATCH_ORBIT_DIR_FIELD};
use crate::app::task::ActFailure;
use crate::app::task::RetryKey;
use crate::app::task::pilot::{PilotRequestMode, TaskPilotSubmission, TaskPilotSubmitError};
use crate::app::task::{TaskDispatchPort, ToolCaller};

/// Why a managed run cannot resume a delivery, and what can.
const RESUME_DELIVERY_REFUSAL: &str = concat!(
    "managed runs cannot resume deliveries; an operator runs ",
    "`orbit.task.recover` with `action: \"resume_delivery\"`, or a resident cycle holding `recover` calls it",
);

impl TaskDispatchPort for TaskPort<'_> {
    fn cancel_for_task_close(
        &self,
        run_id: &str,
        actor: &str,
        reason: &str,
    ) -> Result<bool, OrbitError> {
        cancel_job_run_for_task_close(self.0, run_id, actor, reason)
    }

    type PrForge = PrForgeCheck;

    fn task_tool_availability_refusal(
        &self,
        tool_name: &str,
    ) -> Result<Option<String>, OrbitError> {
        granted_tool_refusal(self.0.host(), tool_name)
    }

    fn implementer_activity_name(&self) -> &'static str {
        IMPLEMENTING_ACTIVITY
    }

    fn required_tool_implementer_disallow_list(&self) -> Result<Option<Vec<String>>, OrbitError> {
        implementing_activity_disallow_list(self.0.host())
    }

    fn unliftable_implementer_requirement(
        &self,
        disallow_list: &[String],
        tool_name: &str,
    ) -> Option<String> {
        unliftable_required_tool_error(IMPLEMENTING_ACTIVITY, disallow_list, tool_name)
    }

    fn candidate_validation_gates(&self) -> HostValidationGates {
        host_validation_gates(self.0)
    }

    fn pr_route_lacks_forge(&self, forge: &PrForgeCheck, tags: &[String], mode: ShipMode) -> bool {
        tags_route_through_pr_pipeline(tags, mode) && forge.require(self.0.base()).is_err()
    }

    fn submit_routine_run(
        &self,
        job_name: &str,
        mut input: Value,
        actor: &str,
        retry_key: Option<RetryKey<'_>>,
        trigger: JobRunTrigger,
    ) -> Result<String, OrbitError> {
        input[ROUTINE_DISPATCH_ORBIT_DIR_FIELD] =
            json!(self.0.base().shared_root().to_string_lossy());
        let submission = PipelineSubmission {
            retry_key,
            trigger,
            ..PipelineSubmission::catalog(job_name, input, Some(actor))
        };
        submit_keyed_pipeline_run(self.0, submission).map(|(result, _)| result.run_id)
    }

    fn check_script_act(&self, script: &str, input: &Value) -> Result<(String, bool), String> {
        check_script_act(self.0.stored(), script, input)
    }

    fn script_act_card(&self, act: &orbit_types::task::ScriptAct) -> Value {
        script_act_card(self.0.stored(), act)
    }

    fn start_script_act(
        &self,
        request_id: &str,
        act: &orbit_types::task::ScriptAct,
        approver: &str,
        via: &str,
    ) -> Result<String, ActFailure> {
        let start = prepare_script_act(self.0.stored(), request_id, act, approver, via)?;
        submit_shipped_keyed_run(
            self.0,
            start.job,
            start.input,
            &start.key,
            approver,
            start.trigger,
        )
        .map(|submitted| submitted.run_id)
        .map_err(ActFailure::of_error)
    }

    fn check_free_form_act(&self, cwd: &str, env: &[String]) -> Result<String, String> {
        check_free_form_act(self.0.base(), cwd, env)
    }

    fn free_form_cwd_in_own_checkout(&self, cwd: &str) -> Result<bool, String> {
        free_form_cwd_in_own_checkout(self.0.base(), cwd)
    }

    fn free_form_checkout_git(
        &self,
        cwd: &str,
    ) -> Result<orbit_common::fs::git::CheckoutGit, String> {
        free_form_checkout_git(self.0.base(), cwd)
    }

    fn free_form_act_card(&self, act: &orbit_types::task::FreeFormAct) -> Value {
        free_form_act_card(self.0.base(), act)
    }

    fn start_free_form_act(
        &self,
        request_id: &str,
        act: &orbit_types::task::FreeFormAct,
        approver: &str,
        via: &str,
    ) -> Result<String, ActFailure> {
        let start = prepare_free_form_act(request_id, act, via);
        submit_shipped_keyed_run(
            self.0,
            start.job,
            start.input,
            &start.key,
            approver,
            start.trigger,
        )
        .map(|submitted| submitted.run_id)
        .map_err(ActFailure::of_error)
    }

    fn answer_script_grant_decision(
        &self,
        request: &DecisionRequest,
        answer_id: &str,
        actor_label: &str,
        via: &str,
    ) -> Result<(), OrbitError> {
        apply_script_grant_answer(self.0.stored(), request, answer_id, actor_label, via)
    }

    fn reserve_task_locks(
        &self,
        input: Value,
        agent: Option<String>,
        model: Option<String>,
        reservation_owner: Option<ReservationOwnerContext>,
    ) -> Result<Value, OrbitError> {
        reserve_task_locks(self.0, input, agent, model, reservation_owner)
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
                .stored()
                .admit_operator_operation("orbit.task.resume_delivery", caller.session_context)?;
            let actor = authority.remote_caller_machine_id.clone().map_or_else(
                || runtime.base().actor().resolve_write_label(None, None),
                Ok,
            )?;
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

    fn resume_failed_run(
        &self,
        source_run_id: &str,
        actor: Option<&str>,
        claim_token: Option<&str>,
    ) -> Result<String, OrbitError> {
        submit_resume_run(self.0, source_run_id, actor, claim_token).map(|invoke| invoke.run_id)
    }

    fn live_pilot_run(&self, task_id: &str) -> Result<Option<String>, OrbitError> {
        live_task_pilot_run(self.0, task_id)
    }
}
