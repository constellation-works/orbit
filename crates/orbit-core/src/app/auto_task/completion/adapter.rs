//! Run the granted completion adapter and read its verdict.

use orbit_automation::condition::CheckedAutoTaskStep;
use orbit_common::process::Launch;
use orbit_engine::activity_job::script_stdout_output;
use orbit_engine::{ScriptStepEnd, ScriptStepRequest, ScriptStepRun};
use orbit_types::task::Task;
use orbit_types::workflow::{
    AUTO_TASK_EVIDENCE_SCHEMA_VERSION, AutoTaskAdapterVerdict, AutoTaskCompletionContract,
    AutoTaskEvidenceCandidate,
};
use serde_json::{Map, Value, json};

use super::trust::{self, TrustedIdentity};
use crate::app::auto_task::step_observation::StepContext;
use crate::app::run::run_script_step;
use crate::runtime::Run;

pub(super) fn run_adapter(
    runtime: &Run,
    step: &StepContext,
    checked: &CheckedAutoTaskStep,
    contract: &AutoTaskCompletionContract,
    trusted: &TrustedIdentity,
    evidence: (
        &AutoTaskEvidenceCandidate,
        &Map<String, Value>,
        &Map<String, Value>,
    ),
    task: &Task,
) -> Result<(AutoTaskAdapterVerdict, String), String> {
    let (candidate, artifacts, artifact_authority) = evidence;
    let unavailable = |why: String| {
        format!(
            "`{}` evidence is unavailable: adapter `{}` {why}",
            contract.contract, contract.adapter
        )
    };
    let tasks = trust::trusted_task_facts(runtime.stored(), contract, candidate, task)
        .map_err(&unavailable)?;
    // Release preparation and security review both rely on pinned survey facts;
    // obtaining them is read-only Git and owner records, never candidate evidence.
    let release_survey = if matches!(contract.form.as_str(), "release-prep" | "security-review") {
        Some(
            trust::trusted_release_survey(runtime.stored(), &trusted.binding.source_revision)
                .map_err(&unavailable)?,
        )
    } else {
        None
    };
    let security_baseline = if contract.form == "security-review" {
        trust::trusted_security_baseline(
            runtime.stored(),
            &trusted.binding.definition,
            &trusted.binding.source_revision,
        )
        .map_err(&unavailable)?
    } else {
        None
    };
    let input = json!({
        "schema_version": AUTO_TASK_EVIDENCE_SCHEMA_VERSION,
        "contract": contract.contract,
        "form": contract.form,
        "trusted": {
            "workspace_id": trusted.binding.workspace_id,
            "definition": trusted.binding.definition,
            "definition_digest": trusted.binding.definition_digest,
            "task_id": trusted.binding.task_id,
            "run_id": trusted.binding.run_id,
            "source_revision": trusted.binding.source_revision,
            "completed_at": trusted.completed_at,
            "execution_machine": trusted.execution_machine,
            "release_survey": release_survey,
            "security_baseline": security_baseline,
            // Owner-stamped writer classes of listed artifacts. Evidence
            // content cannot authenticate itself; only these entries can.
            "artifact_authority": artifact_authority,
        },
        "evidence": {"manifest": candidate, "artifacts": artifacts},
        "tasks": tasks,
    });
    let request = ScriptStepRequest {
        run_id: step.state.run_id.clone(),
        step_id: checked.id.clone(),
        script: contract.adapter.clone(),
        input,
        workspace_path: None,
        timeout_seconds: None,
    };
    let ran = match run_completion_adapter(runtime, &request) {
        ScriptStepRun::Ran(ran) => ran,
        ScriptStepRun::Refused { code, message, .. } => {
            return Err(unavailable(format!("was refused ({code}): {message}")));
        }
    };
    if ran.end != ScriptStepEnd::Exited(0) {
        return Err(unavailable(format!(
            "did not finish cleanly: {:?}",
            ran.end
        )));
    }
    let output = script_stdout_output(&ran.stdout, ran.stdout_over_cap, &ran.output_schema)
        .map_err(|error| unavailable(format!("gave no usable verdict: {error}")))?;
    let verdict: AutoTaskAdapterVerdict = serde_json::from_value(output)
        .map_err(|error| unavailable(format!("gave a malformed verdict: {error}")))?;
    if verdict.schema_version != AUTO_TASK_EVIDENCE_SCHEMA_VERSION
        || verdict.contract != contract.contract
        || verdict.form != contract.form
        || verdict.task_id != trusted.binding.task_id
        || verdict.source_revision != trusted.binding.source_revision
    {
        return Err(unavailable("answered about something else".to_string()));
    }
    Ok((verdict, ran.record.digest))
}

fn run_completion_adapter(runtime: &Run, request: &ScriptStepRequest) -> ScriptStepRun {
    #[cfg(feature = "test-support")]
    if let Some(ran) = super::test_support::completion_adapter_run(request) {
        return ran;
    }
    run_script_step(runtime, request, Launch::plain())
}
