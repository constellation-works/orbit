//! What the approver's card says about each call.

use orbit_common::OrbitError;
use orbit_common::governance::authorization::governed_tool;
use orbit_common::governance::task::task_id_alias_str;
use orbit_tools::ToolExecutionKind;
use orbit_types::task::{
    DecisionAct, DecisionRequest, DecisionRequestState, OrbitAct, Task, decision_answer_line,
};
use orbit_types::tool::{McpCapability, McpIdRoute};
use serde_json::{Value, json};

use super::bind::{CONFIG_SET_TOOL, moved_bindings, setting_key, setting_value};
use super::{preview, summary};
use crate::app::task;
use crate::app::task::decision::{admissibility, approval, backlog_return};
use crate::app::task::{TaskDispatchPort, TaskPublicationPort, TaskRunReadPort};
use crate::app::tool_call::ToolAdmission;
use crate::runtime::{Host, Run};

/// What a card says of a tool with no preview.
const NO_PREVIEW: &str = "No preview. Orbit shows the call, not its effect.";

/// Add the approver's card to each act of the open `request` in its shown
/// form `value`: the call, what the registry declares about its tool, its
/// targets as they read now, a preview where the tool has one, whether the
/// call would be admitted, and who releases it while the act council is on or
/// off. The raiser's words stay on the act and the
/// answer; the card is Orbit's own account, and a surface renders it first.
/// A request that is no longer open gets none: its rows say what happened.
/// `dry_run` asks the tool dispatch whether one act's call would be admitted,
/// without running it. `approved_before` counts the earlier approvals of a
/// line's digest in this workspace; a line approved before belongs in a
/// script.
pub(in crate::app::task::decision) fn attach_act_cards(
    rt_run: &Run,
    jobs: &(impl TaskDispatchPort + TaskPublicationPort + TaskRunReadPort),
    request: &DecisionRequest,
    value: &mut Value,
    dry_run: &dyn Fn(&OrbitAct) -> Result<ToolAdmission, OrbitError>,
    approved_before: &dyn Fn(&str) -> Option<usize>,
) {
    if request.state != DecisionRequestState::Open {
        return;
    }
    let rt = rt_run.host();
    let council = approval::HostCouncil::read(rt.base());
    let has_acts = request.answers.iter().any(|answer| !answer.acts.is_empty());
    if has_acts {
        value["act_asker"] = json!(summary::asker(request));
        if let Some(question) = request
            .summary
            .as_deref()
            .map(summary::clean_full_text)
            .filter(|text| !text.is_empty())
        {
            value["recorded_question"] = json!(question);
        }
    }
    for (index, answer) in request.answers.iter().enumerate() {
        if has_acts
            && !summary::is_core_leave_it(answer)
            && let Some(shown_answer) = value
                .pointer_mut(&format!("/answers/{index}"))
                .and_then(Value::as_object_mut)
        {
            shown_answer.insert(
                "recorded_as".to_string(),
                json!({
                    "label": summary::clean_full_text(&answer.label),
                    "consequence": summary::clean_full_text(&answer.consequence),
                }),
            );
        }
        let mut any_refused = false;
        for (position, act) in answer.acts.iter().enumerate() {
            let (mut card, target) = match act {
                DecisionAct::Orbit(orbit_act) => {
                    let (mut card, mut target) = call_card_with_target(
                        rt,
                        &orbit_act.tool,
                        &orbit_act.input,
                        dry_run(orbit_act),
                    );
                    if card.pointer("/admission/allowed").and_then(Value::as_bool) == Some(true) {
                        let mut extra_refusals =
                            moved_bindings(rt.stored(), std::slice::from_ref(act))
                                .unwrap_or_default();
                        if let Ok(backlog) = backlog_return::refused_backlog_returns(
                            rt_run,
                            std::slice::from_ref(act),
                        ) {
                            extra_refusals.extend(backlog);
                        }
                        if !extra_refusals.is_empty()
                            && let Some(admission) =
                                card.get_mut("admission").and_then(Value::as_object_mut)
                        {
                            admission.insert("allowed".to_string(), json!(false));
                            admission
                                .insert("denial".to_string(), json!(extra_refusals.join("; ")));
                        }
                    }
                    if admissibility::orbit_act_discards_resumable_candidate(rt_run, orbit_act) {
                        any_refused = true;
                    }
                    if card["previewed"] == false
                        && card["admission"]["allowed"] == true
                        && let Ok((operation, call)) = rt
                            .tool_registry()
                            .resolve_tool_call(&orbit_act.tool, orbit_act.input.clone())
                        && let Some(observed) = preview::observed(rt_run, jobs, &operation, &call)
                        && let Ok(effect) = decision_answer_line(&observed.effect, "preview")
                    {
                        card["preview"] = json!(effect);
                        card["previewed"] = json!(true);
                        card["complete"] = json!(observed.complete);
                        target = Some(observed.target);
                        if let Some(number) = observed.repair_pull_request {
                            card["repair_pull_request"] = json!(number);
                        }
                    }
                    (card, target)
                }
                DecisionAct::Script(act) => (jobs.script_act_card(act), None),
                DecisionAct::FreeForm(act) => {
                    let mut card = jobs.free_form_act_card(act);
                    if let Some(shown) = card.as_object_mut() {
                        shown.insert(
                            "approved_before".to_string(),
                            json!(approved_before(&act.digest)),
                        );
                    }
                    (card, None)
                }
            };
            let summary = summary::call(rt, act, target.as_ref(), &card);
            if admissibility::act_card_refused(&card) {
                any_refused = true;
            }
            let release = approval::act_release(rt, council.as_ref(), act);
            if let Some(shown) = card.as_object_mut() {
                shown.insert("approval".to_string(), release.shown());
            }
            if let Some(shown) = value
                .pointer_mut(&format!("/answers/{index}/acts/{position}"))
                .and_then(Value::as_object_mut)
            {
                shown.insert("card".to_string(), card);
                shown.insert("summary".to_string(), summary);
            }
        }
        if any_refused
            && value.get("recommended").and_then(Value::as_str) == Some(answer.id.as_str())
        {
            value["recommended"] = Value::Null;
            value["recommendation"] = Value::Null;
        }
    }
}

/// Orbit's own account of one call of `tool` with `input`, given what a dry
/// run of it found (operator acts §3.1). An act request's card, a
/// next-step press's card and a doctor remediation press's card are all
/// this.
pub(crate) fn call_card(
    rt: &Host,
    tool: &str,
    input: &Value,
    dry_run: Result<ToolAdmission, OrbitError>,
) -> Value {
    call_card_with_target(rt, tool, input, dry_run).0
}

fn call_card_with_target(
    rt: &Host,
    tool: &str,
    input: &Value,
    dry_run: Result<ToolAdmission, OrbitError>,
) -> (Value, Option<Task>) {
    let registry = rt.tool_registry();
    let (operation, call) = registry
        .resolve_tool_call(tool, input.clone())
        .unwrap_or_else(|_| (tool.to_string(), input.clone()));
    let hints = registry.annotations(&operation).unwrap_or_default();
    let governed = governed_tool(&operation);
    let operator_only = governed.is_some_and(|row| {
        !row.allowed.is_empty()
            && row
                .allowed
                .iter()
                .all(|capability| *capability == McpCapability::Operator)
    });
    let mut targets: Vec<String> = Vec::new();
    let mut target = None;
    if (registry.id_route(&operation) == McpIdRoute::Task || operation == "orbit.workflow.land")
        && let Some(id) = task_id_alias_str(&call)
    {
        target = task::get_task(rt.stored(), id).ok();
        targets.push(match &target {
            Some(task) => format!("{} ({}): {}", task.id, task.status, task.title),
            None => format!("{id}: cannot be read now"),
        });
    }
    let mut preview = registry.preview(&operation, &call);
    if operation == CONFIG_SET_TOOL
        && let Some(key) = setting_key(&call)
        && preview::displayable_setting(key)
    {
        match setting_value(rt.base(), key) {
            Ok(current) => {
                let (effect, target) = preview::setting_preview(key, current.as_deref(), &call);
                preview = effect;
                targets.extend(target);
            }
            Err(_) => targets.push(format!("{key}: cannot be read now")),
        }
    }
    let admission = match dry_run {
        Ok(found) => json!({
            "allowed": found.allowed && found.missing.is_empty(),
            "denial": found.denial,
            "missing": found.missing,
        }),
        Err(error) => json!({
            "allowed": false,
            "denial": error.to_string(),
            "missing": [],
        }),
    };
    let preview = preview.and_then(|text| decision_answer_line(&text, "preview").ok());
    let card = json!({
        "tool": tool,
        "command": registry.cli_spelling(&operation),
        "input": input,
        "registry": {
            "writes": registry.execution_kind(&operation) != Some(ToolExecutionKind::ReadOnly),
            "destructive": hints.destructive,
            "idempotent": hints.idempotent,
            "open_world": hints.open_world,
            "operator_only": operator_only,
            "rationale": governed.filter(|_| operator_only).map(|row| row.rationale),
            "plugin": registry
                .plugin_binding(&operation)
                .map(|binding| binding.provenance.name.clone()),
        },
        "targets": targets,
        "preview": preview.as_deref().unwrap_or(NO_PREVIEW),
        "previewed": preview.is_some(),
        "complete": preview.is_some() && preview::complete(&operation, &call),
        "admission": admission,
    });
    (card, target)
}
