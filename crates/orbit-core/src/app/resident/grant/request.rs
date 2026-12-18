//! Raising, rendering and answering resident authority decision requests.

use chrono::Utc;
use orbit_common::{DecisionRefusalCode, OrbitError};
use orbit_types::identity::is_automation_actor;
use orbit_types::task::{
    DecisionBinding, DecisionGate, DecisionRequest, DecisionRequestState, RESIDENT_AUTHORITY_GRANT,
    RESIDENT_AUTHORITY_REJECT, Task,
};
use orbit_types::workflow::{
    RESIDENT_MAX_QUOTE_CHARS, RESIDENT_TAG, ResidentAuthority, ResidentAuthorityEntry,
    ResidentGrantRequest, ResidentRelay, ResidentRight, canonical_rights,
};

use super::authority::{
    ResidentGrantOutcome, append_resident_authority_change, ensure_grantable_workspaces,
    grant_mandate_ended, invalid, read_authority,
};
use super::input::ResidentGrantCaller;
use crate::app::resident::default_right::apply_default_rights_grant_answer;
use crate::app::resident::resident_mandate_from_artifact;
use crate::app::task;
use crate::app::task::{TaskRecordUpdateParams, TaskRecords};
use crate::runtime::Run;

/// The `raised_by` mechanism of a resident grant request.
const RESIDENT_GRANT_MECHANISM: &str = "resident_grant";

/// What a resident asks the operator to add: the rights, the workspaces, and
/// the human's words, quoted verbatim.
pub(super) struct ResidentGrantAsk<'a> {
    pub(super) add: Vec<ResidentRight>,
    pub(super) workspaces: Vec<String>,
    pub(super) quote: Option<&'a str>,
}

/// Raise, or return the open, grant request for exactly this addition.
pub(super) fn raise_resident_grant_request(
    rt: &Run,
    task: &Task,
    authority: ResidentAuthority,
    ask: ResidentGrantAsk<'_>,
    caller: &ResidentGrantCaller,
    writer: &str,
) -> Result<ResidentGrantOutcome, OrbitError> {
    let ResidentGrantAsk {
        add,
        workspaces,
        quote,
    } = ask;
    let quote = quote.unwrap_or_default();
    if quote.trim().is_empty() {
        return Err(OrbitError::PolicyDenied(
            "only the operator widens a resident's authority directly; to ask the human, \
             pass `quote` with their words verbatim and a grant request is raised for them to answer"
                .into(),
        ));
    }
    if quote.chars().count() > RESIDENT_MAX_QUOTE_CHARS {
        return Err(invalid(format!(
            "`quote` must be at most {RESIDENT_MAX_QUOTE_CHARS} characters"
        )));
    }
    let question = grant_request_question(&task.id, &authority, &add, &workspaces);
    let existing = task::get_task_decision_requests(rt, &task.id)?
        .into_iter()
        .find(|request| {
            request.gate == DecisionGate::ResidentAuthority
                && request.state == DecisionRequestState::Open
                && request.binding
                    == (DecisionBinding::ResidentAuthority {
                        revision: authority.revision,
                    })
                && request.resident_grant.as_ref().is_some_and(|grant| {
                    grant.asks_for(&add, &workspaces)
                        && request.summary.as_deref()
                            == Some(
                                grant_request_question(
                                    &task.id,
                                    &authority,
                                    &grant.rights,
                                    &grant.workspaces,
                                )
                                .as_str(),
                            )
                })
        });
    if let Some(existing) = existing {
        return Ok(ResidentGrantOutcome {
            outcome: "requested",
            authority,
            request: Some(existing),
            deduplicated: true,
        });
    }
    let relay = ResidentRelay {
        by: writer.to_string(),
        crew: caller.orchestrator.clone(),
        model: caller.model.clone(),
        session_id: caller.session.origin_session_id.clone(),
    };
    let request = DecisionRequest::new(
        task.id.clone(),
        DecisionGate::ResidentAuthority,
        DecisionGate::resident_authority_answers(),
        DecisionBinding::ResidentAuthority {
            revision: authority.revision,
        },
        RESIDENT_GRANT_MECHANISM.to_string(),
        Utc::now(),
    )
    .with_summary(question, None)
    .with_topic_and_filer(None, writer.to_string())
    .with_category(&rt.base().workspace_id()?)
    .with_resident_grant(ResidentGrantRequest {
        rights: add,
        workspaces,
        quote: quote.to_string(),
        relay,
        default_rights: None,
    });
    rt.stored().stores().task_records().update(
        &task.id,
        TaskRecordUpdateParams {
            actor: writer.to_string(),
            append_history: vec![request.history_entry(writer)],
            ..Default::default()
        },
    )?;
    let stored = task::get_task_decision_requests(rt, &task.id)?
        .into_iter()
        .find(|candidate| candidate.id == request.id)
        .unwrap_or(request);
    Ok(ResidentGrantOutcome {
        outcome: "requested",
        authority,
        request: Some(stored),
        deduplicated: false,
    })
}

/// The gate's write for an allowed answer to a `resident_authority`
/// request, as the human `actor_label`. The caller holds the task's write
/// lock and has refused stale and disallowed answers. `reject` changes
/// nothing; `grant` adds exactly the requested rights and workspaces.
pub(in crate::app::resident) fn apply_resident_grant_answer(
    rt: &Run,
    request: &DecisionRequest,
    answer_id: &str,
    actor_label: &str,
) -> Result<(), OrbitError> {
    let not_applicable = |why: String| {
        OrbitError::decision_refused(
            DecisionRefusalCode::AnswerNotApplicable,
            format!("{why}; nothing was applied and the request stays open"),
        )
    };
    match answer_id {
        RESIDENT_AUTHORITY_REJECT => return Ok(()),
        RESIDENT_AUTHORITY_GRANT => {}
        other => {
            return Err(OrbitError::decision_refused(
                DecisionRefusalCode::AnswerNotAllowed,
                format!("`{other}` is not a grant answer; nothing was applied"),
            ));
        }
    }
    if is_automation_actor(actor_label) {
        return Err(OrbitError::decision_refused(
            DecisionRefusalCode::CallerNotAllowed,
            format!("a resident grant is the human's; `{actor_label}` is automation"),
        ));
    }
    let grant = request.resident_grant.as_ref().ok_or_else(|| {
        not_applicable(format!(
            "decision request `{}` carries no requested addition",
            request.id
        ))
    })?;
    if let Some(default_rights) = &grant.default_rights {
        return apply_default_rights_grant_answer(
            rt.stored(),
            request,
            grant,
            default_rights,
            answer_id,
            actor_label,
        );
    }
    let task_id = request.task_id.as_str();
    let task = task::get_task(rt.stored(), task_id)?;
    if !task.tags.iter().any(|tag| tag == RESIDENT_TAG) {
        return Err(not_applicable(format!(
            "task {task_id} is no longer tagged `{RESIDENT_TAG}`"
        )));
    }
    let history = task::get_task_history(rt.stored(), task_id)?;
    if grant_mandate_ended(task.status, &history)? {
        return Err(not_applicable(format!(
            "task {task_id} has an ended mandate"
        )));
    }
    let authority = read_authority(&history)?;
    let DecisionBinding::ResidentAuthority { revision } = request.binding else {
        return Err(not_applicable(format!(
            "decision request `{}` is not bound to an authority revision",
            request.id
        )));
    };
    if revision != authority.revision {
        return Err(OrbitError::decision_refused(
            DecisionRefusalCode::RequestSuperseded,
            format!(
                "the authority changed since decision request `{}` was raised; nothing was applied",
                request.id
            ),
        ));
    }
    let mandate = resident_mandate_from_artifact(rt, task_id)?
        .map_err(|reason| not_applicable(format!("the mandate is not usable: {reason}")))?;
    ensure_grantable_workspaces(rt.stored(), &mandate, &grant.workspaces)
        .map_err(|error| not_applicable(error.to_string()))?;
    let question = grant_request_question(task_id, &authority, &grant.rights, &grant.workspaces);
    if request.summary.as_deref() != Some(question.as_str()) {
        return Err(not_applicable(format!(
            "decision request `{}` does not disclose the full stored authority scope; reject it and request approval again",
            request.id
        )));
    }
    let entry = ResidentAuthorityEntry {
        revision: authority.revision + 1,
        at: Utc::now(),
        by: actor_label.to_string(),
        via: format!("decision:{}", request.id),
        added: grant
            .rights
            .iter()
            .copied()
            .filter(|right| !authority.holds(*right))
            .collect(),
        workspaces_added: grant
            .workspaces
            .iter()
            .filter(|workspace| !authority.covers(workspace))
            .cloned()
            .collect(),
        quote: Some(grant.quote.clone()),
        relay: Some(grant.relay.clone()),
        ..Default::default()
    };
    // Everything asked for is already held: the answer closes the
    // request without an empty change.
    if !entry.is_widening() {
        return Ok(());
    }
    append_resident_authority_change(rt.stored(), task_id, &authority, entry, None)?;
    Ok(())
}

/// Build the approval question naming every newly effective right/workspace
/// combination that approving `add` and `workspaces` can produce, including
/// stored workspaces currently outside the mandate.
fn grant_request_question(
    task_id: &str,
    authority: &ResidentAuthority,
    add: &[ResidentRight],
    workspaces: &[String],
) -> String {
    let existing_rights = &authority.rights;
    let existing_workspaces = &authority.workspaces;
    let mut resulting_workspaces = existing_workspaces.clone();
    for workspace in workspaces {
        if !resulting_workspaces.contains(workspace) {
            resulting_workspaces.push(workspace.clone());
        }
    }
    let scope = match (!add.is_empty(), !workspaces.is_empty()) {
        (true, true) => {
            if existing_rights.is_empty() {
                format!("{} in {}", names(add), resulting_workspaces.join(", "))
            } else if existing_workspaces.is_empty() {
                let mut combined = existing_rights.clone();
                combined.extend(add.iter().copied());
                let combined = canonical_rights(&combined);
                format!("{} in {}", names(&combined), workspaces.join(", "))
            } else {
                format!(
                    "{} in {} and existing {} in {}",
                    names(add),
                    resulting_workspaces.join(", "),
                    names(existing_rights),
                    workspaces.join(", ")
                )
            }
        }
        (true, false) => {
            if existing_workspaces.is_empty() {
                format!("{} in no workspace", names(add))
            } else {
                format!("{} in {}", names(add), existing_workspaces.join(", "))
            }
        }
        (false, true) => {
            if existing_rights.is_empty() {
                format!("no rights in {}", workspaces.join(", "))
            } else {
                format!(
                    "existing {} in {}",
                    names(existing_rights),
                    workspaces.join(", ")
                )
            }
        }
        (false, false) => "no new rights in no workspace".to_string(),
    };
    format!("Grant {scope} to the resident for {task_id}?")
}

pub(in crate::app::resident) fn names(rights: &[ResidentRight]) -> String {
    rights
        .iter()
        .map(|right| right.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}
