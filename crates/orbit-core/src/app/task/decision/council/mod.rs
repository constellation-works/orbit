//! The act council (operator acts §6.3, §6.4): the machine approver of an
//! act request, run as the shipped `act_council_pipeline` job.
//!
//! Every flow is a method of [`ActCouncils`]. The job's first step seats a
//! council on the open request (`seat_step`); each member then casts one
//! sealed ballot through its run's broker (`cast_ballot`); the last step
//! reports where the council stands (`settle_step`). A council judges the
//! request's recommended option only, and every member that sits must
//! approve: then it answers the request as `act:council`. `report` compares
//! its approvals with what the operator did.
//!
//! No council sits while it is off, or where its approval could release
//! nothing: an act on the floor, and a `free_form` line that asks for more
//! than `[decision.council]` passes or that this host cannot sandbox.
//!
//! The ballot rules are the council's (`orbit_types::task::CouncilPanel`):
//! one ballot per member, `checked` required, and a two-hour window. A
//! council takes no seat, lease or election.

mod ballot;
mod blind;
mod brief;
mod report;
mod seat;
mod step;

use orbit_common::OrbitError;
use orbit_common::protocol::canonical_call_digest;
use orbit_config::CouncilSettings;
use orbit_types::task::{
    ACT_COUNCIL_ACTOR, ActApproval, DecisionAct, DecisionGate, DecisionRequest,
    DecisionRequestState, OrbitAct,
};
use orbit_types::tool::ToolSessionContext;
use serde_json::json;

use super::act::operator_session;
use super::approval::{HostCouncil, act_release, host_council_settings};
use crate::app::exec::RecordedOperation;
use crate::app::exec::record_operation;
use crate::runtime::Run;
use crate::runtime::Stored;

pub(crate) use ballot::CouncilCaller;
pub(crate) use blind::{council_member_read, singular_field};

/// What a council would sit on for one open act request.
pub(crate) struct CouncilPlan {
    /// The option the council judges.
    pub(crate) answer_id: String,
    /// The settings the plan was read from.
    pub(crate) settings: CouncilSettings,
}

impl CouncilPlan {
    /// Digest of the settings the plan was read from: what a council's
    /// approval names as the revision it was given under.
    pub(crate) fn table_revision(&self) -> String {
        table_revision(&self.settings)
    }
}

/// The act council's flows over one runtime: seating, ballots, the
/// approval they come to, and the report.
pub(crate) struct ActCouncils<'rt>(pub(crate) &'rt Run);

impl ActCouncils<'_> {
    /// The council `request` gets as the council reads now, or why it is
    /// the operator's alone: the council is off or unreadable, the request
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
        let council = HostCouncil::read(rt.base()).map_err(|error| error.to_string())?;
        let answer = request
            .recommended
            .as_deref()
            .and_then(|id| request.answer(id))
            .ok_or("the request recommends no option for a council to judge")?;
        if answer.acts.is_empty() {
            return Err("the recommended option carries no act".to_string());
        }
        for act in &answer.acts {
            let release = act_release(rt.host(), Ok(&council), act);
            if release.approval == ActApproval::Operator {
                return Err(release.reason);
            }
        }
        if let Some(reason) = above_settings(&council.settings, &answer.acts) {
            return Err(reason);
        }
        Ok(CouncilPlan {
            answer_id: answer.id.clone(),
            settings: council.settings,
        })
    }
}

/// Digest of the `[decision.council]` settings a council sat under.
pub(crate) fn table_revision(settings: &CouncilSettings) -> String {
    canonical_call_digest(
        "decision.council",
        &json!({
            "crews": settings.crews,
            "sandbox": settings.sandbox,
            "write_roots": settings.write_roots,
            "env_pass": settings.env_pass,
        }),
    )
}

/// Whether a council sits on anything: false while the council is off or its
/// settings cannot be read, when every act is the operator's.
pub(crate) fn act_councils_sit(rt: &crate::runtime::Base) -> bool {
    HostCouncil::read(rt).is_ok_and(|council| council.off_reason().is_none())
}

/// Why a council cannot release `option_acts` on this host although it is on:
/// a `free_form` line it approved would run under the script profile (§5,
/// rule 5), and the line asks for a name `decision.council.env_pass` does not
/// pass, or this host cannot apply the profile. Such an act is the
/// operator's. `decision.council.sandbox = false` lifts both.
fn above_settings(settings: &CouncilSettings, option_acts: &[DecisionAct]) -> Option<String> {
    if !settings.sandbox {
        return None;
    }
    for act in option_acts {
        let DecisionAct::FreeForm(line) = act else {
            continue;
        };
        if let Some(name) = line
            .env
            .iter()
            .find(|name| !settings.env_pass.contains(name))
        {
            return Some(format!(
                "the line asks for `{name}`, which decision.council.env_pass does not pass to a \
                 council-approved line"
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
/// capability, by delegation. Its caller names the request and the settings
/// revision the approval was given under, and each use writes an audit row
/// of its own kind, `act.council_call`, before the call: a use that cannot
/// be audited is refused. The call's writer is `act:council`, from the
/// write provenance the council's answer set.
pub(crate) fn council_call_session(
    rt: &Stored,
    request_id: &str,
    act: &OrbitAct,
) -> Result<ToolSessionContext, OrbitError> {
    let revision = host_council_settings(rt.base())
        .map(|settings| table_revision(&settings))
        .unwrap_or_else(|_| "unreadable".to_string());
    let mut session = operator_session(rt.base());
    session.write_caller = Some(format!(
        "{ACT_COUNCIL_ACTOR} request {request_id} table {revision}"
    ));
    record_operation(
        rt,
        RecordedOperation::CouncilCall {
            request_id,
            act,
            revision: &revision,
            session: &session,
        },
    )?;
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
