//! Validate one assessment and attach the deterministic host findings.

use orbit_types::task::{Task, TaskComplexity};
use serde_json::{Value, json};

use super::admission::PreparedTaskSnapshot;
use super::task::{Assessed, Scope, Settled, refused};
use super::{ApplyContext, footprint, invalid_finding};
use crate::app::port::TaskAutomation;
use crate::app::task;
use crate::app::task::TaskAutomationPort;
use crate::app::task::pilot::OwnerMachineCheck;
use crate::app::task::pilot::attachment_budget::{
    CONTEXT_ATTACHMENT_WARNINGS, over_attachment_findings, resolve_applied_complexity,
};
use crate::app::task::pilot::comment_hygiene::attach_comment_hygiene_hold;
use crate::app::task::pilot::corpus_mapping::blocks_no_diff;
use crate::app::task::pilot::corpus_mapping::drop_unestablished_mapping_warnings;
use crate::app::task::pilot::no_diff::VerifiedNoDiff;
use crate::app::task::pilot::normalize_pilot_self_blockers;
use crate::app::task::pilot::note::settle_notes;
use crate::app::task::pilot::persist::stale_task;
use crate::app::task::pilot::ui_qa::attach_multi_host_qa_warnings;
use crate::app::task::pilot::ui_qa::drop_false_manual_ui_qa_warnings;
use crate::app::task::pilot::ui_qa::drop_post_deploy_multi_host_qa_warnings;
use crate::app::task::pilot::validation_tool::{self, ImplementationLane};
use crate::app::task::pilot::{
    CONTEXT_CREATION_RETAINED, CONTEXT_EVIDENCE_RETAINED, CONTEXT_REAUTHORIZATION_REQUIRED,
    PILOT_NORMALIZATIONS, VALIDATION_TOOL_WARNINGS, consequential, contract_conflicts, feasibility,
    named_step, normalize_evidence_gaps, post_deploy, require_explicit_owner_machine,
    required_machine, required_os, user_facing_ui, validate_recommendations,
};

pub(super) fn assess_with(
    context: &ApplyContext<'_>,
    task_id: &str,
    assessment: &Value,
    snapshot: &PreparedTaskSnapshot,
    scope: Scope,
    pre_current: Option<&Task>,
) -> Settled<Assessed> {
    let action = context.action;
    let mut assessment = assessment.clone();
    let mut pilot_normalizations = normalize_evidence_gaps(&mut assessment)
        .into_iter()
        .collect::<Vec<_>>();
    if normalize_pilot_self_blockers(&mut assessment, task_id) {
        pilot_normalizations.push(json!({
            "field": "blocked_by",
            "dropped_self_reference": task_id,
            "note": format!("warning: dropped self-reference {task_id} from blocked_by"),
        }));
    }
    // Notes add to the assessment and decide nothing: each is checked and kept
    // or dropped on its own, and no outcome here depends on one.
    settle_notes(&mut assessment, context.pilot_notes);
    // A clean model assessment still holds when the text relies on a rejected
    // or archived task. The activity prompt asks for the same entry. The
    // lookup stays in this function, beside the hold it decides.
    if let Some(current) = pre_current {
        named_step::attach_rejected_named_steps(&mut assessment, current, &|id| {
            let task = match task::get_task(context.runtime.stored(), id) {
                Ok(task) => task,
                Err(error) => {
                    tracing::debug!(%error, %id, "named step task was not readable");
                    return None;
                }
            };
            let note = match task::get_task_history(context.runtime.stored(), id) {
                Ok(history) => named_step::closure_note(&history, task.status),
                Err(error) => {
                    tracing::debug!(%error, %id, "named step history was not readable");
                    None
                }
            };
            Some(named_step::NamedStepTask {
                status: task.status,
                note,
            })
        });
    }
    let recommended = validate_recommendations(action, task_id, &assessment)
        .map_err(refused(task_id, "invalid"))?;
    let complexity = resolve_applied_complexity(recommended, snapshot.complexity);
    // The caller shares its pre-lock task read; the locked write re-reads
    // under the task locks, so no decision changes here.
    let Some(current) = pre_current.cloned() else {
        return Err(stale_task(
            task_id,
            "task_deleted",
            "task no longer exists after preparation",
        ));
    };
    invalid_finding::invalid_finding_target(context, task_id, &assessment, &current)?;
    let criteria = current.acceptance_criteria.len();
    contract_conflicts(action, task_id, &assessment, criteria)
        .map_err(refused(task_id, "invalid"))?;
    let native_os = required_os(
        action,
        task_id,
        &assessment,
        &current.acceptance_criteria,
        &current.tags,
        context.workspace_root,
        context.source,
    )
    .map_err(refused(task_id, "invalid"))?;
    let native_machine = required_machine(
        action,
        task_id,
        &assessment,
        criteria,
        context.runtime.stored().automation_execution_location(),
    )
    .map_err(refused(task_id, "invalid"))?;
    let post_deploy = post_deploy(
        action,
        task_id,
        &assessment,
        criteria,
        &native_os,
        native_machine.as_ref(),
    )
    .map_err(refused(task_id, "invalid"))?;
    require_explicit_owner_machine(&OwnerMachineCheck {
        action,
        task_id,
        assessment: &assessment,
        criteria: &current.acceptance_criteria,
        machine: native_machine.as_ref(),
        post_deploy: &post_deploy,
        owner: context.runtime.stored().automation_execution_location(),
    })
    .map_err(refused(task_id, "invalid"))?;
    let user_facing_ui =
        user_facing_ui(action, task_id, &assessment).map_err(refused(task_id, "invalid"))?;
    // A host-computed comment-hygiene batch that came up empty has no work, not
    // a no-diff deliverable.
    let automation = TaskAutomation(context.runtime);
    let source = context.source.map(|_| automation.bounded_source());
    let no_diff_expected = snapshot.comment_hygiene_batch.is_none()
        && !blocks_no_diff(&current.tags, snapshot.agent_corpus_mapping.as_ref())
        && VerifiedNoDiff::expects_no_repository_diff(
            &assessment,
            &scope.after,
            &current.tags,
            source.as_deref(),
        );
    footprint::hold_unresolved_footprint(&mut assessment, recommended, complexity);
    if let Some(batch) = snapshot.comment_hygiene_batch.as_ref() {
        attach_comment_hygiene_hold(&mut assessment, batch);
    }
    // The description-stated subset of an undecided consequential decision.
    // The activity prompt covers the same choice when only pinned source shows it.
    consequential::attach_undecided_consequential_decisions(&mut assessment, &current.description);
    feasibility::attach_claimed_decision_route_warnings(&mut assessment, &current);
    attach_host_findings(
        &mut assessment,
        snapshot,
        &scope,
        complexity,
        pilot_normalizations,
    );
    // The agent may still report screenshot attachment as infeasible. Drop
    // only that claim once the host knows the implement lane can attach;
    // promotion and the stored audit then agree.
    let lane = ImplementationLane::resolve(context.runtime);
    validation_tool::drop_false_artifact_warnings(&mut assessment, &lane, &current.required_tools);
    drop_false_manual_ui_qa_warnings(&mut assessment, &current);
    drop_post_deploy_multi_host_qa_warnings(&mut assessment, &post_deploy);
    attach_multi_host_qa_warnings(&mut assessment, &current, &post_deploy);
    drop_unestablished_mapping_warnings(&mut assessment, snapshot.agent_corpus_mapping.as_ref());
    // An operator-only tool the pilot classified as the change's subject is
    // no validation the lane must run, so its reserved-operation finding goes.
    validation_tool::drop_subject_operator_warnings(&mut assessment, &lane, &current);
    Ok(Assessed {
        assessment,
        after: scope.after,
        complexity,
        required_os: native_os,
        required_machine: native_machine,
        post_deploy,
        user_facing_ui,
        no_diff_expected,
    })
}

/// The pilot never sees the deterministic findings — the lane's
/// validation-tool feasibility [ORB-11980] and this boundary's
/// over-attachment budget [ORB-12228] — so apply attaches them here: every
/// downstream readiness and admission rule then reads one assessment carrying
/// both the agent's findings and the host's.
fn attach_host_findings(
    assessment: &mut Value,
    snapshot: &PreparedTaskSnapshot,
    scope: &Scope,
    complexity: TaskComplexity,
    pilot_normalizations: Vec<Value>,
) {
    let Value::Object(fields) = assessment else {
        return;
    };
    // The host owns the before snapshot. An optional legacy agent echo cannot
    // override it or change audit/replay identity.
    fields.insert(
        "context_files_before".to_string(),
        json!(snapshot.context_files),
    );
    fields.insert(
        VALIDATION_TOOL_WARNINGS.to_string(),
        json!(snapshot.validation_tool_warnings),
    );
    fields.insert("context_files_after".to_string(), json!(scope.after));
    fields.insert(
        "selector_normalizations".to_string(),
        json!(scope.normalizations),
    );
    fields.insert(
        CONTEXT_ATTACHMENT_WARNINGS.to_string(),
        json!(over_attachment_findings(complexity, &scope.after)),
    );
    // Only the host's normalization notes may enter task history.
    fields.remove(PILOT_NORMALIZATIONS);
    if !pilot_normalizations.is_empty() {
        fields.insert(
            PILOT_NORMALIZATIONS.to_string(),
            json!(pilot_normalizations),
        );
    }
    // The context audit fields are host-owned too: a pilot-supplied value
    // never survives, even when the host found nothing.
    for field in [
        CONTEXT_CREATION_RETAINED,
        CONTEXT_EVIDENCE_RETAINED,
        CONTEXT_REAUTHORIZATION_REQUIRED,
    ] {
        fields.remove(field);
    }
    if !scope.retained.is_empty() {
        fields.insert(CONTEXT_CREATION_RETAINED.to_string(), json!(scope.retained));
    }
    if !scope.evidence.is_empty() {
        fields.insert(CONTEXT_EVIDENCE_RETAINED.to_string(), json!(scope.evidence));
    }
    if !scope.reauthorization.is_empty() {
        fields.insert(
            CONTEXT_REAUTHORIZATION_REQUIRED.to_string(),
            json!(scope.reauthorization),
        );
    }
}
