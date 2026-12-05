use orbit_common::OrbitError;
use orbit_common::governance::auto_task::AutoTaskVerb;
use orbit_common::governance::operation::{OperationVerb, Redaction};
use orbit_common::governance::task::TaskVerb;
use orbit_tools::OrbitBuiltinAction;
use orbit_types::identity::normalize_optional_attribution_label;
use orbit_types::telemetry::AuditEventStatus;
use serde_json::{Value, json};

use super::ArtifactRedactionReport;
use crate::OrbitRuntime;
use crate::runtime::audit::system::{
    AuditRunAttribution, SystemAuditEvent, record_system_audit_event,
};

#[derive(Debug)]
pub(super) struct ArtifactTarget<'a> {
    artifact_type: &'static str,
    artifact_id: &'a str,
    task_id: Option<&'a str>,
}

#[derive(Clone, Copy)]
pub(super) enum AuditTarget {
    Task,
    Friction,
    AutoTask,
}

pub(super) fn emit_audit_events(
    runtime: &OrbitRuntime,
    action_target: (OrbitBuiltinAction, AuditTarget),
    response: &Value,
    report: &ArtifactRedactionReport,
    persisted_task_id: Option<&str>,
    agent: Option<&str>,
    model: Option<&str>,
) -> Result<(), OrbitError> {
    let tool_name = action_target.0.tool_name();
    let artifact = artifact_target(action_target.1, response, persisted_task_id)?;
    let actor = normalize_optional_attribution_label(model.or(agent), model)
        .unwrap_or_else(|| runtime.actor_label().to_string());

    for field in &report.fields {
        let redaction_kinds = field
            .kinds
            .iter()
            .map(|kind| kind.as_str())
            .collect::<Vec<_>>();
        let payload = json!({
            "artifact_type": artifact.artifact_type,
            "artifact_id": artifact.artifact_id,
            "field_path": field.field_path,
            "actor": actor,
            "tool_name": tool_name,
            "redaction_kinds": redaction_kinds,
            "redaction_classes": field.classes,
        });
        record_system_audit_event(
            runtime,
            SystemAuditEvent {
                execution_id_prefix: "audit-artifact-redaction",
                command: "artifact_redaction",
                subcommand: Some("field"),
                tool_name: Some(tool_name),
                target_type: artifact.artifact_type,
                target_id: Some(artifact.artifact_id),
                role: &actor,
                status: AuditEventStatus::Success,
                arguments_json: payload.to_string(),
                error_message: None,
                workspace_id: None,
                task_id: artifact.task_id,
                attribution: AuditRunAttribution::Environment { run_id: None },
            },
        )?;
    }
    Ok(())
}

/// Classify coverage and target together, with an explicit decision for every action.
pub(super) fn classify_action(action: OrbitBuiltinAction) -> Option<AuditTarget> {
    match action {
        OrbitBuiltinAction::Task(verb) => match verb {
            TaskVerb::Add
            | TaskVerb::Update
            | TaskVerb::ArtifactPut
            | TaskVerb::ReviewReset
            | TaskVerb::Repilot
            | TaskVerb::Requeue
            | TaskVerb::ResumeDelivery
            | TaskVerb::BlockTriage
            | TaskVerb::ReconcileReview
            | TaskVerb::RetryHandoff
            | TaskVerb::RecoverClaim
            | TaskVerb::RevokeHandoff
            | TaskVerb::Reject => Some(AuditTarget::Task),
            TaskVerb::List
            | TaskVerb::Eligible
            | TaskVerb::Show
            | TaskVerb::Lint
            | TaskVerb::ArtifactGet
            | TaskVerb::LocksList
            | TaskVerb::LocksReserve
            | TaskVerb::LocksRelease
            | TaskVerb::Delete => None,
        },
        OrbitBuiltinAction::Friction(verb) => verb
            .spec()
            .params()
            .any(|param| param.redact != Redaction::None)
            .then_some(AuditTarget::Friction),
        OrbitBuiltinAction::AutoTask(verb) => match verb {
            AutoTaskVerb::Add | AutoTaskVerb::Update => Some(AuditTarget::AutoTask),
            AutoTaskVerb::List
            | AutoTaskVerb::Show
            | AutoTaskVerb::Toggle
            | AutoTaskVerb::Delete
            | AutoTaskVerb::Restore
            | AutoTaskVerb::Mint
            | AutoTaskVerb::Recover
            | AutoTaskVerb::Reset => None,
        },
        OrbitBuiltinAction::Agents(_)
        | OrbitBuiltinAction::Automation(_)
        | OrbitBuiltinAction::Codebase(_)
        | OrbitBuiltinAction::Attention(_)
        | OrbitBuiltinAction::CommandExec
        | OrbitBuiltinAction::Decision(_)
        | OrbitBuiltinAction::DesktopRead
        | OrbitBuiltinAction::DesktopAutomation
        | OrbitBuiltinAction::DesktopTaskSnapshot
        | OrbitBuiltinAction::DesktopTaskWrite
        | OrbitBuiltinAction::Drain(_)
        | OrbitBuiltinAction::Experiment(_)
        | OrbitBuiltinAction::ConfigSet
        | OrbitBuiltinAction::PipelineInvoke
        | OrbitBuiltinAction::PipelineCancel
        | OrbitBuiltinAction::PipelineWait
        | OrbitBuiltinAction::Search(_)
        | OrbitBuiltinAction::Workflow(_)
        | OrbitBuiltinAction::WorkspaceClaim(_)
        | OrbitBuiltinAction::Notice(_)
        | OrbitBuiltinAction::Resident(_)
        | OrbitBuiltinAction::Evolution(_)
        | OrbitBuiltinAction::Memory(_) => None,
    }
}

fn artifact_target<'a>(
    target: AuditTarget,
    response: &'a Value,
    persisted_task_id: Option<&'a str>,
) -> Result<ArtifactTarget<'a>, OrbitError> {
    match target {
        AuditTarget::Task => {
            let id = persisted_task_id.ok_or_else(|| {
                OrbitError::Execution("redaction audit missing persisted task id".to_string())
            })?;
            Ok(ArtifactTarget {
                artifact_type: "task",
                artifact_id: id,
                task_id: Some(id),
            })
        }
        AuditTarget::Friction => Ok(ArtifactTarget {
            artifact_type: "friction",
            artifact_id: response_string(response, "id")?,
            task_id: None,
        }),
        AuditTarget::AutoTask => Ok(ArtifactTarget {
            artifact_type: "auto_task",
            artifact_id: response_string(response, "name")?,
            task_id: None,
        }),
    }
}

fn response_string<'a>(response: &'a Value, field: &str) -> Result<&'a str, OrbitError> {
    response.get(field).and_then(Value::as_str).ok_or_else(|| {
        OrbitError::Execution(format!("redaction audit response missing string `{field}`"))
    })
}
