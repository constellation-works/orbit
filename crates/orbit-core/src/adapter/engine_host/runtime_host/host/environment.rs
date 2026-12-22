//! [`HostEnvironment`] for [`EngineHost`]: each method delegates to a sibling
//! helper grouped by concern, or adapts a type on the way through.

use orbit_common::OrbitError;
use orbit_engine::pr;
use orbit_engine::{HostEnvironment, RunSettings, RuntimeHostRunSettings, git};
use orbit_store::contract::{InvocationQuery, InvocationRecord};
use orbit_tools::ToolContext;
use orbit_types::identity::AgentModelPair;
use orbit_types::record::OrbitEvent;
use orbit_types::telemetry::ProviderLimitObservation;
use orbit_types::workflow::{EngineDeterministicAction, JobRun};
use serde_json::Value;
use std::sync::Arc;

use super::{EngineHost, private_vcs};
use crate::adapter::engine_host::runtime_host::{
    agent, crew, host_metadata, invocation, validation,
};
use crate::adapter::tool_execution::run_tool_with_context;
use crate::app::gc;
use crate::app::run::{cancel_job_run, host_validation_gates};

impl RuntimeHostRunSettings for EngineHost<'_> {
    fn run_settings(&self) -> Arc<RunSettings> {
        Arc::clone(&self.run_settings)
    }
}

impl HostEnvironment for EngineHost<'_> {
    fn hosted_bubblewrap_tests(
        &self,
        repo: &std::path::Path,
        number: u64,
        head: &str,
        final_pass: bool,
    ) -> Result<Option<orbit_types::workflow::ObservedEvidence>, OrbitError> {
        self.runtime
            .host()
            .task_pr_forge()
            .hosted_bubblewrap_tests(repo, number, head, final_pass)
    }

    fn admit_owed_criteria(
        &self,
        task_id: &str,
        run_id: &str,
        owed: &[orbit_types::workflow::OwedCriterion],
    ) -> Result<(), OrbitError> {
        self.ensure_bound_run_not_terminal()?;
        validation::admit_owed_criteria(self.runtime.stored(), task_id, run_id, owed)
    }

    fn outstanding_owed_criteria(
        &self,
        task_id: &str,
        run_id: Option<&str>,
    ) -> Result<Vec<usize>, OrbitError> {
        validation::outstanding_owed_criteria(self.runtime.stored(), task_id, run_id)
    }

    fn required_validation_commands(&self) -> Vec<String> {
        host_validation_gates(self.runtime)
            .gates
            .required_validation_commands
    }

    fn review_baseline_commands(&self) -> Vec<String> {
        host_validation_gates(self.runtime).gates.baseline_commands
    }

    fn validation_gates(&self) -> orbit_types::workflow::HostValidationGates {
        host_validation_gates(self.runtime)
    }

    fn record_validated_tree(&self, tree: &orbit_engine::ValidatedTree) -> Result<(), OrbitError> {
        validation::record_validated_tree(self.runtime.host(), tree)
    }

    fn validated_tree(
        &self,
        run_id: &str,
    ) -> Result<Option<orbit_engine::ValidatedTree>, OrbitError> {
        validation::validated_tree(self.runtime.host(), run_id)
    }

    fn agent_provider_config(&self) -> std::collections::HashMap<String, String> {
        agent::agent_provider_config(self.runtime.base())
    }

    fn agent_subprocess_environment(&self, required_env_vars: &[&str]) -> Vec<(String, String)> {
        self.runtime
            .base()
            .agent_session_environment(required_env_vars)
    }

    fn crew_agent_subprocess_environment(
        &self,
        crew_env: &[orbit_types::identity::CrewEnvVar],
        required_env_vars: &[&str],
    ) -> Vec<(String, String)> {
        self.runtime
            .base()
            .crew_agent_session_environment(crew_env, required_env_vars)
    }

    fn validation_command(&self) -> &dyn orbit_engine::validation::CommandPort {
        self
    }

    fn validation_subprocess_environment(&self) -> orbit_exec::ValidationEnvironment {
        self.runtime.base().validation_environment()
    }

    fn refresh_persistence_after_cli_provider(&self) -> Result<(), OrbitError> {
        host_metadata::refresh_persistence_after_cli_provider(self.runtime.stored())
    }

    fn record_event(&self, event: OrbitEvent) -> Result<(), OrbitError> {
        self.runtime.base().record_event(event)
    }

    fn list_job_runs_for_gc(&self) -> Result<Vec<JobRun>, OrbitError> {
        gc::list_job_runs_for_worktree_gc(self.runtime)
    }

    fn lookup_task_for_worktree_gc(
        &self,
        run_id: &str,
        task_id: &str,
    ) -> orbit_engine::WorktreeGcTaskLookup {
        gc::worktree_gc_task_lookup(self.runtime, run_id, task_id)
    }

    fn worktree_gc_task_lookup_scope(&self, run_id: &str) -> Option<String> {
        gc::worktree_gc_task_lookup_scope(self.runtime.stored(), run_id)
    }

    fn settled_claim_for_worktree_gc(&self, run_id: &str) -> Option<String> {
        gc::worktree_gc_settled_claim(self.runtime.stored(), run_id)
    }

    fn live_claim_for_worktree_gc(&self, run_id: &str) -> Option<String> {
        gc::worktree_gc_live_claim(self.runtime.stored(), run_id)
    }

    fn gc_scratch(
        &self,
        retention_hours: u64,
    ) -> Result<Option<orbit_engine::ScratchGcReport>, OrbitError> {
        gc::gc_scratch_by_age(self.runtime.stored(), retention_hours).map(Some)
    }

    fn cancel_job_run(&self, run_id: &str) -> Result<(), OrbitError> {
        cancel_job_run(self.runtime, run_id).map(|_| ())
    }

    fn resolved_agent_model_pair(&self, agent_cli: &str) -> Option<AgentModelPair> {
        invocation::resolved_agent_model_pair(self.runtime.stored(), agent_cli)
    }

    fn invocation_records(
        &self,
        query: InvocationQuery,
    ) -> Result<Vec<InvocationRecord>, OrbitError> {
        invocation::invocation_records(self.runtime.stored(), query)
    }

    fn record_provider_limit(
        &self,
        observation: &ProviderLimitObservation,
    ) -> Result<(), OrbitError> {
        invocation::record_provider_limit(self.runtime.stored(), observation)
    }

    fn record_provider_usage_reading(
        &self,
        observations: &[ProviderLimitObservation],
    ) -> Result<(), OrbitError> {
        invocation::record_provider_usage_reading(self.runtime.stored(), observations)
    }

    fn activity_implementer_identity(
        &self,
        input: &Value,
    ) -> Result<(Option<String>, Option<String>), OrbitError> {
        invocation::activity_implementer_identity(self.runtime.stored(), input)
    }

    fn resolved_crew_model(&self, run_id: &str) -> Result<Option<String>, OrbitError> {
        crew::resolved_crew_model(self.runtime.stored(), run_id)
    }

    fn run_tool_with_context(
        &self,
        name: &str,
        input: Value,
        tool_context: ToolContext,
    ) -> Result<Value, OrbitError> {
        run_tool_with_context(self.runtime, name, input, tool_context)
    }

    fn git_reader(&self) -> Option<&dyn git::Reader> {
        Some(self)
    }

    fn git_writer(&self, run_id: Option<&str>) -> Result<Option<&dyn git::Writer>, OrbitError> {
        self.authorize_git_push(run_id)?;
        Ok(Some(self))
    }

    fn git_index_writer(
        &self,
        run_id: Option<&str>,
    ) -> Result<Option<&dyn git::IndexWriter>, OrbitError> {
        self.authorize_vcs_write("git_commit", run_id)?;
        Ok(Some(self))
    }

    fn git_rewriter(&self, run_id: Option<&str>) -> Result<Option<&dyn git::Rewriter>, OrbitError> {
        self.authorize_vcs_write("git_rebase", run_id)?;
        Ok(Some(self))
    }

    fn git_integrator(
        &self,
        action: EngineDeterministicAction,
        run_id: Option<&str>,
    ) -> Result<Option<&dyn git::Integrator>, OrbitError> {
        self.authorize_integration(action, run_id)?;
        Ok(Some(self))
    }

    fn pr_reader(&self) -> Option<&dyn orbit_engine::pr::Reader> {
        Some(self)
    }

    fn pr_publisher(&self) -> pr::Binding<'_, dyn pr::Publisher + '_> {
        pr::Binding::Bound(self)
    }

    fn pr_merger(&self) -> pr::Binding<'_, dyn pr::Merger + '_> {
        if self.has_owner_checkout() {
            pr::Binding::Bound(self)
        } else {
            pr::Binding::Unavailable
        }
    }

    fn run_private_vcs_operation(
        &self,
        operation: &str,
        input: Value,
    ) -> Result<Value, OrbitError> {
        private_vcs::run_private_vcs_operation(self, operation, input)
    }
}
