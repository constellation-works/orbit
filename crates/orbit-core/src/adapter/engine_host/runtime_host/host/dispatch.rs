//! [`Dispatch`] for [`EngineHost`]: each method delegates to a sibling
//! helper grouped by concern, or adapts a type on the way through.

use orbit_common::OrbitError;
use orbit_common::process::Launch;
use orbit_engine::{
    Dispatch, DispatchError, ResolvedCliExecutor, ResolvedSandbox, ResolvedShellExecutor,
    SteeringGateReading, SteeringRoundAdmission,
};
use orbit_tools::ToolContext;
use orbit_types::workflow::{
    CommentLogMark, DeferralProbe, ExperimentActivityOverlay, NamespaceProbe, PilotNotesResolution,
    TagInstruction,
};
use serde_json::Value;
use std::collections::HashMap;
use std::path::Path;

use super::EngineHost;
use crate::adapter::engine_host::actions::{cli_executor, dispatch, sandbox, task_context};
use crate::adapter::engine_host::runtime_host::{agent, invocation, recovery};
use crate::app::resident;
use crate::app::run::{
    load_script_act, record_script_act, run_script_line, run_script_step, verify_script_output_set,
};
use crate::app::task;
use crate::app::task::find_decision_request;
use crate::unit::tag_instruction::pilot_notes_for_activity;

impl Dispatch for EngineHost<'_> {
    fn checkout_none(&self, run_id: &str) -> Result<bool, DispatchError> {
        self.runtime
            .stored()
            .stores()
            .jobs()
            .get_run_binding(run_id)
            .map(|binding| binding.is_some_and(|binding| binding.checkout_none))
            .map_err(|error| DispatchError::JobExecution(error.to_string()))
    }

    fn run_script_step(
        &self,
        request: &orbit_engine::ScriptStepRequest,
        launch: Launch<'_>,
    ) -> orbit_engine::ScriptStepRun {
        run_script_step(self.runtime, request, launch)
    }

    fn run_script_line(
        &self,
        run_id: &str,
        step_id: &str,
        line: &orbit_engine::ScriptStepLine,
        launch: Launch<'_>,
    ) -> orbit_engine::ScriptStepRun {
        run_script_line(self.runtime.stored(), run_id, step_id, line, launch)
    }

    fn load_script_act(
        &self,
        run_id: &str,
        request_id: &str,
    ) -> Result<orbit_engine::ScriptActLoaded, orbit_engine::ScriptActRefusal> {
        let found = find_decision_request(self.runtime, request_id, None, false);
        load_script_act(self.runtime.stored(), run_id, request_id, found)
    }

    fn record_script_act(&self, run_id: &str, request_id: &str, end: &orbit_engine::ScriptActEnd) {
        record_script_act(self.runtime, run_id, request_id, end);
    }

    fn verify_script_output_set(
        &self,
        consumer_run_id: &str,
        set: &orbit_types::workflow::activity_job::ScriptOutputSet,
    ) -> Result<(), String> {
        verify_script_output_set(self.runtime.stored(), consumer_run_id, set)
    }

    fn run_deterministic(
        &self,
        action: &str,
        config: &Value,
        input: &Value,
        tool_context: ToolContext,
    ) -> Result<Value, DispatchError> {
        if let Some(run_id) = self.bound_run_id() {
            match self
                .runtime
                .stored()
                .stores()
                .jobs()
                .get_job_run_state(run_id)
            {
                Ok(Some(state)) if state.is_terminal() => {
                    return Err(DispatchError::RunTerminal {
                        run_id: run_id.to_string(),
                        state,
                    });
                }
                Ok(_) => {}
                Err(error) => {
                    return Err(DispatchError::JobExecution(format!(
                        "read lifecycle state of run '{run_id}': {error}"
                    )));
                }
            }
        }
        dispatch::run_deterministic(self.runtime, action, config, input, tool_context)
    }

    /// [ORB-10385] Report this binary's deterministic-action registry so job
    /// validation can reject a catalog asset naming an action we cannot
    /// dispatch, before the run admits a task or builds a worktree.
    fn has_deterministic_action(&self, action: &str) -> bool {
        dispatch::is_deterministic_action_registered(action)
    }

    fn resolve_cli_executor(&self, provider: &str) -> Result<ResolvedCliExecutor, DispatchError> {
        cli_executor::resolve_cli_executor(self.runtime.stored(), provider)
    }

    fn resolve_local_shell_executor(
        &self,
        executor: &str,
    ) -> Result<ResolvedShellExecutor, DispatchError> {
        cli_executor::resolve_local_shell_executor(self.runtime.stored(), executor)
    }

    fn provider_cli_config(&self, provider: &str) -> HashMap<String, String> {
        invocation::provider_cli_config(self.runtime.base(), provider)
    }

    fn resolve_executor_sandbox(
        &self,
        provider: &str,
        #[cfg(target_os = "macos")] fs_profile: Option<&str>,
        #[cfg(not(target_os = "macos"))] _fs_profile: Option<&str>,
        #[cfg(target_os = "macos")] subprocess_cwd: Option<&Path>,
        #[cfg(not(target_os = "macos"))] _subprocess_cwd: Option<&Path>,
    ) -> Result<Option<ResolvedSandbox>, DispatchError> {
        sandbox::resolve_executor_sandbox(
            self.runtime.stored(),
            self.runtime.base().env(),
            provider,
            #[cfg(target_os = "macos")]
            fs_profile,
            #[cfg(not(target_os = "macos"))]
            _fs_profile,
            #[cfg(target_os = "macos")]
            subprocess_cwd,
            #[cfg(not(target_os = "macos"))]
            _subprocess_cwd,
        )
    }

    fn task_context_for_agent_input(
        &self,
        run_id: &str,
        step_id: &str,
        input: &Value,
    ) -> Result<Option<Value>, DispatchError> {
        task_context::task_context_for_agent_input(self.runtime, run_id, step_id, input)
    }

    fn tag_instructions_for_activity(
        &self,
        run_id: &str,
        activity_name: &str,
        input: &Value,
    ) -> Result<Vec<TagInstruction>, DispatchError> {
        agent::tag_instructions_for_activity(self.runtime, run_id, activity_name, input)
    }

    fn pilot_notes_for_activity(
        &self,
        _run_id: &str,
        activity_name: &str,
        input: &Value,
    ) -> Option<PilotNotesResolution> {
        pilot_notes_for_activity(self.runtime.base(), activity_name, input)
    }

    fn notices_for_agent_input(
        &self,
        run_id: &str,
        activity_name: &str,
        input: &Value,
    ) -> Option<orbit_types::workflow::FleetNoticeBrief> {
        task_context::notices_for_agent_input(self.runtime, run_id, activity_name, input)
    }

    fn experiment_overlays_for_activity(
        &self,
        run_id: &str,
        activity_name: &str,
        input: &Value,
    ) -> Result<Vec<ExperimentActivityOverlay>, DispatchError> {
        agent::experiment_overlays_for_activity(self.runtime, run_id, activity_name, input)
    }

    fn acquire_deferred_footprint(
        &self,
        run_id: &str,
        activity_name: &str,
    ) -> Result<(), DispatchError> {
        recovery::acquire_deferred_footprint(self.runtime, run_id, activity_name)
    }

    fn mid_run_steering_enabled(&self) -> bool {
        self.runtime.host().mid_run_steering().enabled
    }

    fn record_resident_continuity_rebuilt(
        &self,
        run_id: &str,
        reason: &str,
    ) -> Result<(), OrbitError> {
        resident::record_resident_cycle_event_for_run(
            self.runtime.host(),
            run_id,
            resident::ResidentCycleEvent::ContinuityRebuilt {
                reason: reason.to_string(),
            },
        )
    }

    fn record_resident_conversation_ref(
        &self,
        run_id: &str,
        reference: &str,
    ) -> Result<(), OrbitError> {
        resident::record_resident_cycle_event_for_run(
            self.runtime.host(),
            run_id,
            resident::ResidentCycleEvent::ConversationCaptured {
                reference: reference.to_string(),
            },
        )
    }

    fn steering_gate(
        &self,
        run_id: &str,
        task_id: &str,
        candidate_source: Option<&str>,
    ) -> Result<SteeringGateReading, OrbitError> {
        task::steering_gate_reading(self.runtime.host(), run_id, task_id, candidate_source)
    }

    fn admit_steering_round(
        &self,
        run_id: &str,
        task_id: &str,
        outstanding: &[CommentLogMark],
        candidate_source: Option<&str>,
    ) -> Result<SteeringRoundAdmission, OrbitError> {
        task::admit_steering_round(
            self.runtime.host(),
            run_id,
            task_id,
            outstanding,
            candidate_source,
        )
    }

    fn run_deferral_probe(
        &self,
        probe: &DeferralProbe,
        provider: Option<&str>,
        fs_profile: Option<&str>,
        cwd: &Path,
    ) -> NamespaceProbe {
        orbit_engine::run_deferral_probe(self, probe, provider, fs_profile, cwd)
    }
}
