//! The act council (operator acts §6.3, §6.4): the machine approver of an
//! act request, run as the shipped `act_council_pipeline` job.
//!
//! Every flow is a method of [`ActCouncils`]. The job's first step seats a
//! council on the open request (`seat_step`); each member then casts one
//! sealed ballot through its run's broker (`cast_ballot`); the last step
//! reports where the council stands (`settle_step`). A council judges the
//! request's recommended option only, at the strictest threshold the
//! `[acts]` table gives that option's acts. Under
//! `acts.machine_approval = "on"` reaching the threshold answers the
//! request as `act:council`; under `shadow` the ballots are only recorded
//! and the operator decides. `report` compares the two.
//!
//! No council sits where its approval could release nothing: an act on the
//! floor, and a `free_form` line the host could only run above
//! `[acts.council_ceiling]` or outside the script profile.
//!
//! The ballot rules are the quorum panel's
//! (`orbit_types::workflow::ConsensusPanel`); nothing else of seat
//! consensus is used.

mod ballot;
mod blind;
mod brief;
mod report;
mod seat;
mod step;

use orbit_common::OrbitError;
use orbit_common::observability::audit_id::audit_execution_id;
use orbit_common::protocol::canonical_call_digest;
use orbit_config::ActsSettings;
use orbit_store::contract::AuditEventInsertParams;
use orbit_types::task::{
    ACT_COUNCIL_ACTOR, ActApproval, CouncilRuns, DecisionAct, DecisionGate, DecisionRequest,
    DecisionRequestState, OrbitAct,
};
use orbit_types::telemetry::AuditEventStatus;
use orbit_types::tool::{McpCapability, ToolSessionContext};
use serde_json::{Value, json};

use super::act::operator_session;
use super::approval::{council_release, host_acts};
use crate::OrbitRuntime;
use crate::app::task::TaskDispatchPort;
use crate::runtime::Stored;

pub(crate) use ballot::CouncilCaller;
pub(crate) use blind::{council_member_read, singular_field};

/// What a council would sit on for one open act request.
pub(crate) struct CouncilPlan {
    /// The option the council judges.
    pub(crate) answer_id: String,
    /// The strictest threshold among the option's acts.
    pub(crate) approval: ActApproval,
    /// The table the plan was read from.
    pub(crate) acts: ActsSettings,
}

impl CouncilPlan {
    /// Digest of the table the plan was read from: what a council's
    /// approval names as the revision it was given under.
    pub(crate) fn table_revision(&self) -> String {
        table_revision(&self.acts)
    }
}

/// The act council's flows over one runtime: seating, ballots, the
/// approval they come to, and the report.
pub(crate) struct ActCouncils<'rt>(pub(crate) &'rt OrbitRuntime);

impl ActCouncils<'_> {
    /// The council `request` gets as the host's table reads now, or why it is
    /// the operator's alone: the table is off or unreadable, the request
    /// recommends no option that carries an act, or one of that option's acts
    /// is on the floor.
    pub(crate) fn plan(&self, request: &DecisionRequest) -> Result<CouncilPlan, String> {
        let rt = self.0;
        if request.gate != DecisionGate::ActRequest {
            return Err("only an act request gets a council".to_string());
        }
        if request.state != DecisionRequestState::Open {
            return Err(format!("the request is {}", request.state.as_str()));
        }
        let acts = host_acts(rt.base());
        let answer = request
            .recommended
            .as_deref()
            .and_then(|id| request.answer(id))
            .ok_or("the request recommends no option for a council to judge")?;
        if answer.acts.is_empty() {
            return Err("the recommended option carries no act".to_string());
        }
        let jobs = crate::app::port::TaskJob(rt);
        let mut approval = ActApproval::Single;
        for act in &answer.acts {
            let grants_script = match act {
                DecisionAct::Script(script) => jobs
                    .script_act_card(script)
                    .get("grant_and_run")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                DecisionAct::Orbit(_) | DecisionAct::FreeForm(_) => false,
            };
            let release = council_release(rt.host(), acts.as_ref(), act, grants_script);
            if release.approval == ActApproval::Operator {
                return Err(release.reason);
            }
            approval = approval.max(release.approval);
        }
        let acts = acts.map_err(|error| error.to_string())?;
        if let Some(reason) = above_ceiling(&acts, &answer.acts) {
            return Err(reason);
        }
        Ok(CouncilPlan {
            answer_id: answer.id.clone(),
            approval,
            acts,
        })
    }
}

/// Digest of the `[acts]` keys a council reads.
pub(crate) fn table_revision(acts: &ActsSettings) -> String {
    canonical_call_digest(
        "acts",
        &json!({
            "machine_approval": acts.machine_approval.as_str(),
            "orbit": acts.orbit.as_str(),
            "script": acts.script.as_str(),
            "free_form": acts.free_form.as_str(),
            "council": acts.council,
            "council_runs": acts.council_runs.as_str(),
            "council_ceiling": {
                "write_roots": acts.council_ceiling.write_roots,
                "network": acts.council_ceiling.network.as_str(),
                "env_pass": acts.council_ceiling.env_pass,
            },
        }),
    )
}

/// Whether a council sits on anything: false while the host's table is
/// `off` or cannot be read, when every act is the operator's.
pub(crate) fn act_councils_sit(rt: &crate::runtime::Base) -> bool {
    host_acts(rt).is_ok_and(|acts| acts.machine_approval != orbit_types::task::MachineApproval::Off)
}

/// Why a council cannot release `option_acts` on this host although the
/// table lets it: a `free_form` line it approved would run under the script
/// profile at `[acts.council_ceiling]` (§5, rule 5), and the line asks for
/// a name the ceiling does not pass, or this host cannot apply the profile.
/// Such an act is the operator's. `acts.council_runs = "host"` lifts both.
fn above_ceiling(acts: &ActsSettings, option_acts: &[DecisionAct]) -> Option<String> {
    if acts.council_runs == CouncilRuns::Host {
        return None;
    }
    for act in option_acts {
        let DecisionAct::FreeForm(line) = act else {
            continue;
        };
        if let Some(name) = line
            .env
            .iter()
            .find(|name| !acts.council_ceiling.env_pass.contains(name))
        {
            return Some(format!(
                "the line asks for `{name}`, which acts.council_ceiling.env_pass does not pass to \
                 a council-approved line"
            ));
        }
        if let Err(reason) = orbit_exec::probe_script_sandbox() {
            return Some(format!(
                "a council-approved line runs only under the script profile, which this host \
                 cannot apply: {reason}"
            ));
        }
    }
    None
}

/// The session a council-approved `orbit` act is called under: the operator
/// capability, by delegation. Its caller names the request and the table
/// revision the approval was given under, and each use writes an audit row
/// of its own kind, `act.council_call`, before the call: a use that cannot
/// be audited is refused. The call's writer is `act:council`, from the
/// write provenance the council's answer set.
pub(crate) fn council_call_session(
    rt: &Stored,
    request_id: &str,
    act: &OrbitAct,
) -> Result<ToolSessionContext, OrbitError> {
    let revision = host_acts(rt.base())
        .map(|acts| table_revision(&acts))
        .unwrap_or_else(|_| "unreadable".to_string());
    let mut session = operator_session(rt.base());
    session.write_caller = Some(format!(
        "{ACT_COUNCIL_ACTOR} request {request_id} table {revision}"
    ));
    let base = rt.base();
    let row = AuditEventInsertParams {
        execution_id: audit_execution_id("act-council-call"),
        command: "act.council_call".to_string(),
        subcommand: None,
        tool_name: Some(act.tool.clone()),
        target_type: Some("decision_request".to_string()),
        target_id: Some(request_id.to_string()),
        role: "system".to_string(),
        status: AuditEventStatus::Success,
        exit_code: 0,
        duration_ms: 0,
        working_directory: base.paths().repo_root.to_string_lossy().into_owned(),
        arguments_json: Some(
            json!({
                "request_id": request_id,
                "table_revision": revision,
                "act_digest": act.digest,
                "writer": ACT_COUNCIL_ACTOR,
            })
            .to_string(),
        ),
        stdout_truncated: None,
        stderr_truncated: None,
        error_message: None,
        host: base
            .env()
            .hostname()
            .and_then(std::ffi::OsStr::to_str)
            .map(ToOwned::to_owned),
        pid: std::process::id(),
        session_id: None,
        workspace_id: session.workspace_id.clone(),
        caller_machine_id: None,
        caller_machine_name: None,
        process_machine_id: None,
        process_machine_name: None,
        transport: None,
        effective_capabilities: [McpCapability::Operator].into_iter().collect(),
        origin_session_id: None,
        mcp_call_id: None,
        lease_id: None,
        task_id: None,
        job_run_id: None,
        activity_id: None,
        step_index: None,
    };
    crate::app::exec::record_audit_event(rt, &row)?;
    Ok(session)
}

/// The model family a crew's member belongs to: its model's, else its
/// provider's.
fn member_family(provider: &str, model: &str) -> Option<String> {
    orbit_types::identity::infer_agent_family_from_model(model)
        .or_else(|| orbit_types::identity::infer_agent_family_from_model(provider))
}

/// A refused ballot, naming the request.
fn not_this_council(request_id: &str, why: impl std::fmt::Display) -> OrbitError {
    OrbitError::decision_refused(
        orbit_common::DecisionRefusalCode::CallerNotAllowed,
        format!(
            "decision request `{request_id}` took no council ballot: {why}. Nothing was recorded"
        ),
    )
}
