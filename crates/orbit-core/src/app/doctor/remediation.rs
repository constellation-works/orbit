//! A doctor remediation that is one Orbit call, run from the dashboard's
//! Doctor page (operator acts §9, stage 8).
//!
//! A row whose remediation names exactly one Orbit write, with its complete
//! input, carries that call ([`RemediationCall`]). The Doctor page gives it a
//! button in place of the copy button. A press first reads the call's card,
//! the act card of §3.1, then runs the call at once as the operator, with no
//! act request.
//!
//! Each read and run derives the call again by running the check's own
//! probe, so the operator acts on the condition as it is now, not on the
//! report they read. The run refuses a call other than the one the card
//! showed, and one the check no longer names: a second press after the call
//! landed finds the check passing and runs nothing. The call goes through the
//! tool entry an approved act's apply uses, under the same operator session,
//! so every guard in it still runs and can still refuse, and its refusal
//! reaches the operator unchanged.

use orbit_common::OrbitError;
use serde_json::{Value, json};

use super::{DoctorProbe, RemediationCall, WorkspaceDoctorResult, doctor_report_probes};
use crate::app::exec::note_sent_name;
use crate::app::task::{call_card, checked_write_call, operator_session};
use crate::app::tool_call::ToolInvocationPort;
use crate::runtime::Host;

/// What a press asks to run: the call its card showed.
pub(super) struct RemediationPress<'a> {
    pub(super) check: &'a str,
    pub(super) tool: &'a str,
    pub(super) input: &'a Value,
}

/// The probe that reports `check`, which a press runs again for the rows it
/// reads, or why there is none.
pub(super) fn check_probe(check: &str) -> Result<DoctorProbe, OrbitError> {
    doctor_report_probes()
        .find(|probe| probe.name == check)
        .copied()
        .ok_or_else(|| {
            OrbitError::InvalidInput(format!("no doctor check is named `{check}`; nothing ran"))
        })
}

/// The card a press of `check`'s remediation shows, from `rows`, the check's
/// probe run now: the command the remediation names, the call, and Orbit's
/// account of it.
pub(super) fn remediation_card(
    rt: &Host,
    tools: &dyn ToolInvocationPort,
    check: &str,
    rows: Vec<WorkspaceDoctorResult>,
) -> Result<Value, OrbitError> {
    let call = current_call(rt, check, rows)?;
    let dry_run = tools.dry_run_tool(&call.tool, &call.input, operator_session(rt.base()));
    Ok(json!({
        "check": check,
        "command": call.command,
        "tool": call.tool,
        "input": call.input,
        "card": call_card(rt, &call.tool, &call.input, dry_run),
    }))
}

/// Run a check's remediation once, as the operator, when `rows`, the check's
/// probe run now, still name the call its card showed. Answers the call as
/// made and the tool's own answer; a tool's refusal is returned as it is.
pub(super) fn run_remediation(
    rt: &Host,
    tools: &dyn ToolInvocationPort,
    press: RemediationPress<'_>,
    rows: Vec<WorkspaceDoctorResult>,
) -> Result<Value, OrbitError> {
    let RemediationPress { check, tool, input } = press;
    if tool.trim().is_empty() || !input.is_object() {
        return Err(OrbitError::InvalidInput(format!(
            "a remediation run names the `tool` and `input` the `{check}` card showed; nothing ran"
        )));
    }
    let call = current_call(rt, check, rows)?;
    if call.tool == tool {
        note_sent_name("tool");
    }
    if call.tool != tool || call.input != *input {
        return Err(OrbitError::InvalidInput(format!(
            "the `{check}` check's remediation changed since its card was read: it is now `{}` with {}. Nothing ran; read the card again",
            call.tool, call.input
        )));
    }
    let output = tools.run_tool_command_with_session(
        &call.tool,
        call.input.clone(),
        None,
        None,
        operator_session(rt.base()),
    )?;
    Ok(json!({
        "check": check,
        "command": call.command,
        "tool": call.tool,
        "input": call.input,
        "output": output,
    }))
}

/// The call `check`'s remediation names in `rows`, or why it has none a
/// press can make.
fn current_call(
    rt: &Host,
    check: &str,
    rows: Vec<WorkspaceDoctorResult>,
) -> Result<RemediationCall, OrbitError> {
    let mut calls = rows
        .into_iter()
        .filter(|row| row.check_name == check)
        .filter_map(|row| row.call);
    let (Some(call), None) = (calls.next(), calls.next()) else {
        return Err(OrbitError::InvalidInput(format!(
            "the `{check}` check names no single call to run now; nothing ran. Refresh doctor to read it again"
        )));
    };
    checked_write_call(rt, &call.tool, &call.input).map_err(|reason| {
        OrbitError::InvalidInput(format!(
            "the `{check}` check's remediation cannot run as written: {reason}. Nothing ran"
        ))
    })?;
    Ok(call)
}
