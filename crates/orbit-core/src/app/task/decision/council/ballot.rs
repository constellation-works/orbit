//! A council member's ballot: admitted only from the broker of the live
//! council run started for the request, one per member, each with
//! `checked`.

use orbit_common::governance::decision::DecisionVerb;
use orbit_common::governance::operation::OperationVerb;
use orbit_common::{DecisionRefusalCode, OrbitError};
use orbit_types::task::{
    ACT_COUNCIL_ACTOR, ACT_COUNCIL_BALLOT_EVENT, ACT_COUNCIL_VERDICTS, ActCouncilBallot,
    ActCouncilState, BallotCheck, CouncilBallot, DecisionGate, DecisionRequestState,
    TaskHistoryEntry,
};
use serde_json::{Value, json};

use super::{ActCouncils, member_family, not_this_council};
use crate::app::task::TaskRecordUpdateParams;
use crate::app::task::TaskRecords;
use crate::app::task::decision::listing::find_decision_request;
use crate::app::task::decision::query::local_task_decision_requests;

/// The run a ballot arrived from, as its broker authenticated it. None of
/// it is the caller's to claim.
pub(crate) struct CouncilCaller<'a> {
    /// The job run the broker serves.
    pub(crate) run_id: &'a str,
    /// The provider and model that run dispatched.
    pub(crate) provider: Option<&'a str>,
    pub(crate) model: Option<&'a str>,
}

impl ActCouncils<'_> {
    /// Record the ballot `input` carries (`id`, `answer`, `checked`, optional
    /// `note`) for the member `caller` is, and act on what the council then
    /// comes to: under `on`, reaching the threshold answers the request as
    /// `act:council` and runs its acts. Returns the member's receipt; the other
    /// ballots stay sealed.
    pub(crate) fn cast_ballot(
        &self,
        caller: &CouncilCaller<'_>,
        input: &Value,
    ) -> Result<Value, OrbitError> {
        let rt = self.0;
        rt.stored().ensure_coordination_task_write_permitted()?;
        // A ballot is an answer: its spec refuses the fields resident
        // consensus took before anything is recorded.
        DecisionVerb::Answer
            .spec()
            .parse_input_fields(input.clone())?;
        let request_id = text(input, "id").ok_or_else(|| {
            OrbitError::InvalidInput("a council ballot names its decision request in `id`".into())
        })?;
        let verdict = text(input, "answer")
            .filter(|verdict| ACT_COUNCIL_VERDICTS.contains(verdict))
            .ok_or_else(|| {
                OrbitError::decision_refused(
                    DecisionRefusalCode::AnswerNotAllowed,
                    format!(
                        "a council ballot answers `approve`, `decline` or `pass_up`; nothing was recorded for decision request `{request_id}`"
                    ),
                )
            })?;
        let checked = checked(input)?;
        let note = text(input, "note");
        let mut fields: Vec<(&str, &str)> = Vec::new();
        if let Some(note) = note {
            fields.push(("note", note));
        }
        for check in &checked {
            fields.push(("checked", check.id.as_str()));
            fields.push(("checked", check.confirmed.as_str()));
        }
        super::blind::refuse_identity_in_text(rt.host(), &fields)?;
        let (task_id, _) =
            find_decision_request(rt, request_id, None, false)?.ok_or_else(|| {
                OrbitError::decision_refused(
                    DecisionRefusalCode::RequestNotFound,
                    format!("no decision request `{request_id}` in this workspace"),
                )
            })?;
        let mut receipt = None;
        rt.stored().stores()
            .tasks()
            .with_task_write_lock(&task_id, &mut || {
                let read = || -> Result<_, OrbitError> {
                    Ok(local_task_decision_requests(rt, &task_id)?
                        .requests
                        .into_iter()
                        .find(|request| request.id == request_id))
                };
                let request = read()?
                    .filter(|request| request.gate == DecisionGate::ActRequest)
                    .ok_or_else(|| not_this_council(request_id, "it is not an act request"))?;
                let council = request
                    .act_council
                    .as_deref()
                    .ok_or_else(|| not_this_council(request_id, "no council sits on it"))?;
                if council.run_id != caller.run_id {
                    return Err(not_this_council(
                        request_id,
                        format!(
                            "a ballot is admitted only from the council run started for the request, and run `{}` is not that run",
                            caller.run_id
                        ),
                    ));
                }
                let live = rt
                    .stored().stores()
                    .jobs()
                    .get_job_run_state(caller.run_id)?
                    .is_some_and(|state| !state.is_terminal());
                if !live {
                    return Err(not_this_council(
                        request_id,
                        format!("council run `{}` is no longer running", caller.run_id),
                    ));
                }
                if request.state != DecisionRequestState::Open {
                    return Err(not_this_council(
                        request_id,
                        format!("the request is {}", request.state.as_str()),
                    ));
                }
                let now = chrono::Utc::now();
                if !council.accepts_ballots(now) {
                    return Err(not_this_council(
                        request_id,
                        "its council has settled and the request is the operator's",
                    ));
                }
                let member = caller
                    .provider
                    .zip(caller.model)
                    .and_then(|(provider, model)| {
                        council.members.iter().find(|member| {
                            member.provider.eq_ignore_ascii_case(provider)
                                && member.model == model
                                && council.panel.can_vote(&member.member)
                        })
                    })
                    .ok_or_else(|| {
                        not_this_council(
                            request_id,
                            "this run seats no member who may still vote; a member casts one ballot",
                        )
                    })?;
                let ballot = ActCouncilBallot {
                    run_id: caller.run_id.to_string(),
                    ballot: CouncilBallot {
                        request_id: request_id.to_string(),
                        reader: member.member.clone(),
                        answer_id: verdict.to_string(),
                        checked: checked.clone(),
                        note: note.map(str::to_string),
                        reader_family: member_family(&member.provider, &member.model),
                        same_family: member.same_family,
                        lease_term: None,
                        at: now,
                    },
                };
                let entry = TaskHistoryEntry::new(now, ACT_COUNCIL_ACTOR, ACT_COUNCIL_BALLOT_EVENT)
                    .with_note(serde_json::to_string(&ballot).ok())
                    .with_operation_id(Some(request_id.to_string()));
                rt.stored().stores().task_records().update(
                    &task_id,
                    TaskRecordUpdateParams {
                        actor: ACT_COUNCIL_ACTOR.to_string(),
                        append_history: vec![entry],
                        ..Default::default()
                    },
                )?;
                let member = member.member.clone();
                let council = read()?
                    .and_then(|request| request.act_council)
                    .ok_or_else(|| {
                        OrbitError::Execution(format!(
                            "the council on decision request `{request_id}` vanished after a ballot was recorded"
                        ))
                    })?;
                receipt = Some((member, council));
                Ok(())
            })?;
        let (member, council) = receipt.ok_or_else(|| {
            OrbitError::Execution(format!(
                "the ballot on decision request `{request_id}` was not recorded"
            ))
        })?;
        let mut shown = json!({
            "recorded": true,
            "request_id": request_id,
            "member": member,
            "answer": verdict,
            "votes_cast": council.panel.ballots.len(),
            "members": council.members.len(),
            "council": match council.state {
                ActCouncilState::Open => "open",
                ActCouncilState::Approved => "approved",
                ActCouncilState::ToOperator => "to_operator",
            },
            "shadow": council.shadow,
        });
        if council.state == ActCouncilState::Approved && !council.shadow {
            // The ballot stands whatever the approval comes to: a refusal here
            // leaves the request open for the operator.
            match self.answer(request_id, &council.answer_id, caller.run_id) {
                Ok(request) => shown["request_state"] = json!(request.state.as_str()),
                Err(error) => {
                    tracing::warn!(
                        request = %request_id,
                        "the council reached its threshold, but its approval was refused: {error}"
                    );
                    shown["approval_refused"] = json!(error.to_string());
                }
            }
        }
        Ok(shown)
    }
}

fn text<'a>(input: &'a Value, field: &str) -> Option<&'a str> {
    input[field]
        .as_str()
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

/// The ballot's `checked` list: a ballot without one is refused.
fn checked(input: &Value) -> Result<Vec<BallotCheck>, OrbitError> {
    let checks: Vec<BallotCheck> =
        serde_json::from_value(input["checked"].clone()).unwrap_or_default();
    if checks.is_empty()
        || checks
            .iter()
            .any(|entry| entry.id.trim().is_empty() || entry.confirmed.trim().is_empty())
    {
        return Err(OrbitError::PolicyDenied(
            "consensus_checked_required: checked must list record ids and what was confirmed"
                .to_string(),
        ));
    }
    Ok(checks)
}
