use orbit_common::OrbitError;
use serde_json::Value;

use super::ci::{ci_commit_check_runs, ci_commit_jobs, ci_job_log};
use super::ci_rerun::ci_rerun_failed;
use super::identifier::Identifier;
use super::pr::{
    pr_close, pr_create, pr_list, pr_list_open, pr_merge, pr_merge_capabilities,
    pr_required_checks, pr_status, pr_update_branch, pr_view,
};
use super::push_retry::{push, push_candidate_ref};
use crate::context::VcsEnvironment;

/// Execute the VCS operations owned by deterministic shipment automation.
///
/// This boundary is deliberately separate from `ToolRegistry`: the operation
/// labels are engine-private, are never advertised to agents, and do not pass
/// through public tool authorization or activity allowlists.
pub(in crate::executor::automation::vcs) fn run(
    process_env: &dyn VcsEnvironment,
    operation: &str,
    input: &Value,
) -> Result<Value, OrbitError> {
    super::quota_scope::run(operation, input, || {
        let identifier = Identifier::parse(operation).ok_or_else(|| {
            OrbitError::InvalidInput(format!(
                "unknown private automation VCS operation '{operation}'"
            ))
        })?;
        run_operation(process_env, identifier, input)
    })
}

fn run_operation(
    process_env: &dyn VcsEnvironment,
    operation: Identifier,
    input: &Value,
) -> Result<Value, OrbitError> {
    match operation {
        Identifier::CiRerunPlan => super::ci_rerun::ci_rerun_plan(process_env, input),
        Identifier::CiCurrentGates => super::emission::current_gates(process_env, input),
        Identifier::CiEmissionEvidence => super::emission::evidence(process_env, input),
        Identifier::CiEmissionObserve => super::emission::observe(process_env, input),
        Identifier::Push => push(process_env, input),
        Identifier::CandidateRefPush => push_candidate_ref(process_env, input),
        Identifier::EvidenceRefPush => super::evidence::push_evidence_ref(process_env, input),
        Identifier::PrList => pr_list(process_env, input),
        Identifier::PrListOpen => pr_list_open(process_env, input),
        Identifier::PrCreate => pr_create(process_env, input),
        Identifier::PrAddLabels => super::pr::add_labels(process_env, input),
        Identifier::PrView => pr_view(process_env, input),
        Identifier::PrEditBody => super::pr::edit_pr_body(process_env, input),
        Identifier::PrReady => super::pr::mark_pr_ready(process_env, input),
        Identifier::PrMerge => pr_merge(process_env, input),
        Identifier::PrMergeCapabilities => pr_merge_capabilities(process_env, input),
        Identifier::PrStatus => pr_status(process_env, input),
        Identifier::PrRequiredChecks => pr_required_checks(process_env, input),
        Identifier::PrClose => pr_close(process_env, input),
        Identifier::PrUpdateBranch => pr_update_branch(process_env, input),
        Identifier::PrRetriggerChecks => super::pr::pr_retrigger_checks(process_env, input),
        Identifier::CiPrerequisiteEvidence => super::prerequisite::evidence(process_env, input),
        Identifier::CiPrerequisiteObserve => super::prerequisite::observe(process_env, input),
        Identifier::CiCommitCheckRuns => ci_commit_check_runs(process_env, input),
        Identifier::CiCommitJobs => ci_commit_jobs(process_env, input),
        Identifier::CiJobLog => serde_json::to_value(ci_job_log(process_env, input)?)
            .map_err(|error| OrbitError::Execution(error.to_string())),
        Identifier::CiRerunFailed => ci_rerun_failed(process_env, input),
        Identifier::CiCheckAnnotations => {
            super::check_annotations::ci_check_annotations(process_env, input)
        }
    }
}
