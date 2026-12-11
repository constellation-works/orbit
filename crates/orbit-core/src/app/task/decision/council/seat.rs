//! Seating a council on an open act request, and reading where it stands.

use orbit_common::OrbitError;
use orbit_types::identity::{infer_agent_family_from_model, resolve_crew, same_crew_family};
use orbit_types::task::{
    ACT_COUNCIL_ACTOR, ACT_COUNCIL_SEATED_EVENT, ActCouncil, ActCouncilMember, ActCouncilState,
    DecisionGate, DecisionRequest, DecisionRequestState, MachineApproval, TaskHistoryEntry,
};
use orbit_types::workflow::ConsensusPanel;
use serde_json::{Value, json};

use super::brief::member_brief;
use super::{ActCouncils, CouncilPlan, member_family};
use crate::app::task::TaskRecordUpdateParams;
use crate::app::task::TaskRecords;
use crate::app::task::decision::listing::decision_request_shown;
use crate::app::task::decision::query::local_task_decision_requests;
use crate::runtime::Host;
use crate::unit::executor::can_inspect;

/// Who raised a request, as far as its record says.
struct Raiser {
    crew: Option<String>,
    /// The writer labels and model the raise recorded, lower-cased.
    labels: Vec<String>,
    family: Option<String>,
}

impl Raiser {
    fn of(request: &DecisionRequest) -> Self {
        let actor = request.actor.as_deref();
        let labels: Vec<String> = [
            request.filer.as_deref(),
            actor.map(|actor| actor.label.as_str()),
            actor.and_then(|actor| actor.model.as_deref()),
        ]
        .into_iter()
        .flatten()
        .map(|label| label.trim().to_lowercase())
        .filter(|label| !label.is_empty())
        .collect();
        let family = labels
            .iter()
            .find_map(|label| infer_agent_family_from_model(label));
        Self {
            crew: actor.and_then(|actor| actor.crew.clone()),
            labels,
            family,
        }
    }

    /// Whether the raiser is known by a model, not only by its family.
    fn names_model(&self) -> bool {
        self.labels
            .iter()
            .any(|label| self.family.as_deref() != Some(label.as_str()))
    }

    /// Whether the raiser runs on the crew `name`, which dispatches `model`
    /// on `provider`. A crew is its family: `fast` and `fast@xhigh` share one
    /// model and account, so a raiser on either sits out for both.
    fn runs_on(&self, name: &str, provider: &str, model: &str) -> bool {
        let model = model.trim().to_lowercase();
        self.crew
            .as_deref()
            .is_some_and(|crew| same_crew_family(crew, name))
            || self.labels.contains(&model)
            // A raiser known only by family could be any crew of it.
            || (!self.names_model()
                && self.family.is_some()
                && member_family(provider, &model) == self.family)
    }
}

impl ActCouncils<'_> {
    /// Seat the council of run `run_id` on the open act request task `task_id`
    /// holds, and return the members to start: one for each crew of
    /// `acts.council` the raiser does not run on, each with its brief. Nothing
    /// is seated, and no member starts, when the request is the operator's
    /// alone or a council already settled it. With `inspects`, the members read
    /// a pinned revision, so a crew that cannot inspect source refuses the
    /// seating like a crew that cannot be dispatched.
    pub(crate) fn seat(
        &self,
        run_id: &str,
        task_id: &str,
        inspects: bool,
    ) -> Result<Value, OrbitError> {
        let rt = self.0;
        rt.ensure_coordination_task_write_permitted()?;
        let mut seated = None;
        rt.stores().tasks().with_task_write_lock(task_id, &mut || {
            seated = Some(self.seat_locked(run_id, task_id, inspects)?);
            Ok(())
        })?;
        let (request, council) = match seated {
            Some(Ok(seating)) => seating,
            Some(Err(reason)) => return Ok(not_seated(&reason)),
            None => return Ok(not_seated("the task could not be read")),
        };
        let shown = decision_request_shown(rt, &request.id, Some(&request.task_id)).ok();
        let brief = member_brief(shown.as_ref(), &request, &council);
        let members: Vec<Value> = council
            .members
            .iter()
            .filter(|member| council.panel.can_vote(&member.member))
            .enumerate()
            .map(|(index, member)| {
                json!({
                    "member": member.member,
                    "crew": member.crew,
                    "request_id": request.id,
                    "brief": brief,
                    "partition_index": index,
                })
            })
            .collect();
        Ok(json!({
            "seated": true,
            "request_id": request.id,
            "answer_id": council.answer_id,
            "approval": council.approval.as_str(),
            "shadow": council.shadow,
            "member_count": members.len(),
            "members": members,
        }))
    }

    /// Where the council of run `run_id` stands on the act request task
    /// `task_id` holds, for the job's last step. The tally is given once the
    /// council has handed a live request to the operator or the request has
    /// closed; until then the ballots stay sealed and only their count shows.
    pub(crate) fn settle(&self, run_id: &str, task_id: &str) -> Result<Value, OrbitError> {
        let found = local_task_decision_requests(self.0, task_id)?
            .requests
            .into_iter()
            .filter(|request| request.gate == DecisionGate::ActRequest)
            .find_map(|request| {
                let council = request.act_council.as_deref()?.clone();
                (council.run_id == run_id).then_some((request, council))
            });
        let Some((request, council)) = found else {
            return Ok(json!({
                "seated": false,
                "outcome": "no_council",
            }));
        };
        let closed = request.state != DecisionRequestState::Open;
        let outcome = match council.state {
            ActCouncilState::Open => "open",
            ActCouncilState::Approved if council.shadow => "shadow_approved",
            ActCouncilState::Approved => "approved",
            ActCouncilState::ToOperator => "to_operator",
        };
        let mut settled = json!({
            "seated": true,
            "request_id": request.id,
            "request_state": request.state.as_str(),
            "outcome": outcome,
            "shadow": council.shadow,
            "approval": council.approval.as_str(),
            "members": council.members.len(),
            "votes_cast": council.panel.ballots.len(),
        });
        if let Some(reason) = &council.to_operator {
            settled["to_operator"] = json!(reason);
        }
        if closed || (council.state == ActCouncilState::ToOperator && !council.shadow) {
            settled["tally"] = json!(council.panel.tally);
        }
        Ok(settled)
    }

    /// The seating, under the holder's write lock: the request and its council
    /// as recorded, or why none sits.
    fn seat_locked(
        &self,
        run_id: &str,
        task_id: &str,
        inspects: bool,
    ) -> Result<Result<(DecisionRequest, ActCouncil), String>, OrbitError> {
        let rt = self.0;
        let Some(request) = local_task_decision_requests(rt, task_id)?
            .requests
            .into_iter()
            .find(|request| {
                request.gate == DecisionGate::ActRequest
                    && request.state == DecisionRequestState::Open
            })
        else {
            return Ok(Err(format!("task {task_id} holds no open act request")));
        };
        if let Some(council) = request.act_council.as_deref() {
            if council.state != ActCouncilState::Open {
                return Ok(Err(
                    "a council already settled this request; it is the operator's".to_string(),
                ));
            }
            if council.run_id == run_id {
                let council = council.clone();
                return Ok(Ok((request, council)));
            }
            let live = rt
                .stores()
                .jobs()
                .get_job_run_state(&council.run_id)?
                .is_some_and(|state| !state.is_terminal());
            if live {
                return Ok(Err(format!(
                    "council run {} is still sitting on this request",
                    council.run_id
                )));
            }
        }
        let plan = match self.plan(&request) {
            Ok(plan) => plan,
            Err(reason) => return Ok(Err(reason)),
        };
        let council = match seating(rt.host(), run_id, &request, &plan, inspects) {
            Ok(council) => council,
            Err(reason) => return Ok(Err(reason)),
        };
        let entry = TaskHistoryEntry::new(
            council.panel.opened_at,
            ACT_COUNCIL_ACTOR,
            ACT_COUNCIL_SEATED_EVENT,
        )
        .with_note(serde_json::to_string(&council).ok())
        .with_operation_id(Some(request.id.clone()));
        rt.stores().task_records().update(
            task_id,
            TaskRecordUpdateParams {
                actor: ACT_COUNCIL_ACTOR.to_string(),
                append_history: vec![entry],
                ..Default::default()
            },
        )?;
        Ok(Ok((request, council)))
    }
}

fn not_seated(reason: &str) -> Value {
    json!({
        "seated": false,
        "reason": reason,
        "member_count": 0,
        "members": [],
    })
}

/// The council `plan` seats on `request` for run `run_id`, or why the
/// request is the operator's: a listed crew this workspace cannot dispatch
/// (unknown or disabled, or, with `inspects`, unable to read pinned source),
/// or nobody left to sit. A member that would fail at launch is never seated,
/// since it would count toward the threshold and stall the council.
fn seating(
    rt: &Host,
    run_id: &str,
    request: &DecisionRequest,
    plan: &CouncilPlan,
    inspects: bool,
) -> Result<ActCouncil, String> {
    let crews = rt.admission_crew_settings();
    let raiser = Raiser::of(request);
    let mut members = Vec::new();
    let mut sat_out = Vec::new();
    for name in &plan.acts.council {
        // An entry is a crew name or `<crew>@<effort>`; the registry holds
        // only the base tables, so resolve it as member dispatch does.
        let crew = resolve_crew(name, &crews.crews).map_err(|error| {
            format!(
                "acts.council lists crew `{name}`, which this workspace cannot dispatch: {error}"
            )
        })?;
        let crew = &crew;
        if !crew.enabled {
            return Err(format!(
                "acts.council lists {}",
                orbit_config::disabled_crew_message(crew.base_name())
            ));
        }
        let model = crew.assignment.model.as_str();
        let provider = crew.assignment.provider.as_str();
        if raiser.runs_on(name, provider, model) {
            sat_out.push(name.clone());
            continue;
        }
        if inspects
            && !can_inspect(rt.stored(), crew).map_err(|error| {
                format!("acts.council crew `{name}` could not be checked for inspection: {error}")
            })?
        {
            return Err(format!(
                "acts.council lists crew `{name}`, which cannot inspect the pinned source: its \
                 provider `{provider}` has no CLI runtime or its executor declares no \
                 `inspection_args`"
            ));
        }
        let same_family = raiser
            .family
            .as_ref()
            .zip(member_family(provider, model))
            .map(|(raiser, member)| *raiser == member);
        members.push(ActCouncilMember {
            member: format!("member-{}", members.len() + 1),
            crew: name.clone(),
            provider: crew.assignment.provider.clone(),
            model: model.to_string(),
            same_family,
        });
    }
    if members.is_empty() {
        return Err(
            "every crew of acts.council sits out, because the raiser runs on it".to_string(),
        );
    }
    let required = ActCouncil::required_of(plan.approval, members.len());
    Ok(ActCouncil {
        request_id: request.id.clone(),
        run_id: run_id.to_string(),
        answer_id: plan.answer_id.clone(),
        approval: plan.approval,
        shadow: plan.acts.machine_approval == MachineApproval::Shadow,
        table_revision: plan.table_revision(),
        panel: ConsensusPanel {
            seats: members.iter().map(|member| member.member.clone()).collect(),
            required,
            opened_at: chrono::Utc::now(),
            ballots: Vec::new(),
            tally: Default::default(),
        },
        members,
        sat_out,
        state: ActCouncilState::Open,
        to_operator: None,
    })
}
