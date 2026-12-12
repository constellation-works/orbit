//! A plugin request's apply step, in two phases: admitted under the task
//! lock, then run once that lock is released.

use orbit_common::security::redaction::redact_sensitive_env_text;
use orbit_common::security::release::sha256_hex;
use orbit_common::{DecisionRefusalCode, OrbitError};
use orbit_types::task::{
    DECISION_APPLIED_EVENT, DecisionApplied, DecisionApplyOutcome, DecisionApplyProvenance,
    DecisionApplyRecord, DecisionApplyState, DecisionRequest, TaskHistoryEntry,
};
use serde_json::{Value, json};

use super::PluginApplyCall;
use crate::app::task::ApplyToolAllowlist;
use crate::app::task::SYSTEM_ACTOR_LABEL;
use crate::app::task::TaskRecordUpdateParams;
use crate::app::task::{TaskPluginApplyPort, TaskRecords};
use crate::runtime::Run;

/// Longest one-line apply outcome summary a `decision_applied` entry keeps.
const APPLY_SUMMARY_MAX_CHARS: usize = 300;

/// Phase 1 of a plugin request's apply step, under the task lock: the
/// plugin must still be installed, enabled here and in this workspace,
/// and its apply tool still allowed at the manifest digest the request
/// recorded (§12.5). Any of those failing refuses `plugin_unavailable`
/// and writes nothing, so the request stays open.
pub(super) fn admit_plugin_apply(
    rt: &Run,
    request: &DecisionRequest,
    answer_id: &str,
    note: Option<&str>,
    actor_label: &str,
    via: &str,
) -> Result<PluginApplyCall, OrbitError> {
    let unavailable = |why: &str| {
        OrbitError::decision_refused(
            DecisionRefusalCode::PluginUnavailable,
            format!(
                "decision request `{}` cannot be applied: {why}; nothing was applied and the request stays open",
                request.id
            ),
        )
    };
    let Some(apply) = request.plugin_apply.as_deref() else {
        return Err(OrbitError::decision_refused(
            DecisionRefusalCode::AnswerNotApplicable,
            format!(
                "decision request `{}` names no apply tool; nothing was applied",
                request.id
            ),
        ));
    };
    let installed = rt
        .stored()
        .stores()
        .host_store()
        .read()?
        .plugin()
        .get(&apply.plugin)?
        .filter(|row| row.enabled)
        .ok_or_else(|| unavailable("its plugin is not installed and enabled on this host"))?;
    if installed.manifest_digest != apply.manifest_digest {
        return Err(unavailable(
            "its plugin's installed manifest changed since the request was raised",
        ));
    }
    if !rt.host().plugin_load().is_active(&apply.plugin)
        || !crate::app::port::TaskPluginApply(rt).plugin_enabled_in_workspace(&apply.plugin)?
        || !rt.host().tool_registry().is_active(&apply.tool)
    {
        return Err(unavailable("its plugin is not enabled in this workspace"));
    }
    let allowlist =
        ApplyToolAllowlist::new(&rt.base().global_root(), rt.stored().stores().host_store());
    allowlist
        .verify_installed(&installed, &apply.tool)
        .and_then(|()| allowlist.require_allowed(&apply.tool, &apply.manifest_digest))
        .map_err(|_| {
            unavailable(
                "its apply tool is not allowed on this host at the manifest digest the request recorded",
            )
        })?;
    let mut input = apply.input.clone();
    let Some(fields) = input.as_object_mut() else {
        return Err(unavailable("its pinned apply input is not a JSON object"));
    };
    fields.insert(
        "decision".to_string(),
        json!({
            "request_id": request.id,
            "answer": answer_id,
            "revision": apply.revision,
            "answered_by": actor_label,
            "via": via,
            "note": note,
        }),
    );
    let pinned = serde_json::to_vec(&apply.input)
        .map_err(|error| OrbitError::Execution(format!("serialize apply input: {error}")))?;
    Ok(PluginApplyCall {
        task_id: request.task_id.clone(),
        request_id: request.id.clone(),
        tool: apply.tool.clone(),
        input,
        record: DecisionApplyRecord {
            tool: apply.tool.clone(),
            input_sha256: sha256_hex(&pinned),
            revision: apply.revision.clone(),
            state: DecisionApplyState::Pending,
            // No backend runs a call past this ceiling, so a pending
            // apply older than it plus the grace never finished.
            timeout_ms: Some(orbit_tools::plugin::PLUGIN_TIMEOUT_CEILING_MS),
            writer_pid: Some(std::process::id()),
            code: None,
            summary: None,
            finished_at: None,
        },
        decision: DecisionApplyProvenance {
            request_id: request.id.clone(),
            answered_by: actor_label.to_string(),
            via: via.to_string(),
        },
    })
}

/// Phase 2, with the task lock released: run the apply tool once and
/// append its `decision_applied` outcome; a timed-out call records
/// `unknown`. Returns whether an outcome was recorded. The answer stands
/// either way, and nothing retries it.
pub(super) fn run_plugin_decision_apply(rt: &Run, call: PluginApplyCall) -> bool {
    let PluginApplyCall {
        task_id,
        request_id,
        tool,
        input,
        decision,
        ..
    } = call;
    let result =
        crate::app::port::TaskPluginApply(rt).run_decision_apply_tool(&tool, input, decision);
    let (outcome, code, summary) = match result {
        Ok(output) => (
            DecisionApplyOutcome::Applied,
            None,
            output.get("summary").and_then(Value::as_str).map(one_line),
        ),
        // A timed-out call cannot say whether its effect happened. The
        // outcome is recorded so every later read, in any process, sees
        // `unknown` at once; nothing retries it.
        Err(error) if error.is_timeout() => {
            tracing::warn!(
                request = %request_id,
                tool = %tool,
                "decision apply tool timed out; its outcome is unknown and is not retried"
            );
            (
                DecisionApplyOutcome::Unknown,
                Some(error.wire_code().to_string()),
                Some("the apply call timed out; its effect is unknown".to_string()),
            )
        }
        Err(error) => (
            DecisionApplyOutcome::Failed,
            Some(error.wire_code().to_string()),
            Some(one_line(&redact_sensitive_env_text(&error.to_string()))),
        ),
    };
    let finished_at = chrono::Utc::now();
    let applied = DecisionApplied {
        request_id: request_id.clone(),
        outcome,
        code,
        summary,
        finished_at,
        acts: Vec::new(),
    };
    let entry = TaskHistoryEntry::new(finished_at, SYSTEM_ACTOR_LABEL, DECISION_APPLIED_EVENT)
        .with_note(serde_json::to_string(&applied).ok())
        .with_operation_id(Some(request_id.clone()));
    let written = rt
        .stored()
        .stores()
        .tasks()
        .with_task_write_lock(&task_id, &mut || {
            rt.stored().stores().task_records().update(
                &task_id,
                TaskRecordUpdateParams {
                    actor: SYSTEM_ACTOR_LABEL.to_string(),
                    append_history: vec![entry.clone()],
                    ..Default::default()
                },
            )?;
            Ok(())
        });
    if let Err(error) = written {
        tracing::warn!(
            request = %request_id,
            "could not record the decision apply outcome: {error}"
        );
        return false;
    }
    true
}

/// `text` on one line, at most [`APPLY_SUMMARY_MAX_CHARS`] characters.
fn one_line(text: &str) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match line.char_indices().nth(APPLY_SUMMARY_MAX_CHARS) {
        Some((end, _)) => format!("{}…", &line[..end]),
        None => line,
    }
}
