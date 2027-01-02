//! Granting, narrowing, workspace validation and authority history.

use chrono::{DateTime, Utc};
use orbit_common::{DecisionRefusalCode, OrbitError};
use orbit_types::task::{
    DecisionBinding, DecisionRequest, TaskArtifact, TaskHistoryEntry, TaskStatus,
};
use orbit_types::workflow::{
    RESIDENT_MANDATE_ARTIFACT, RESIDENT_TAG, RESIDENT_VIA_NARROWING, RESIDENT_VIA_OPERATOR,
    ResidentAuthority, ResidentAuthorityChange, ResidentAuthorityEntry, ResidentMandate,
    ResidentRight, canonical_rights,
};

use super::input::ResidentGrantCaller;
use super::request::{ResidentGrantAsk, raise_resident_grant_request};
use crate::app::resident::control::{ResidentControlState, resident_control_from_history};
use crate::app::resident::{resident_mandate_ended, resident_mandate_from_artifact};
use crate::app::task;
use crate::app::task::{TaskRecordUpdateParams, TaskRecords};
use crate::runtime::workspace::catalog::WorkspaceScope;
use crate::runtime::{Host, Run, Stored};

/// One grant call's change.
#[derive(Debug, Clone, Default)]
pub struct ResidentGrantParams {
    /// The mandate's assignment task.
    pub task_id: String,
    /// Rights to add.
    pub add: Vec<ResidentRight>,
    /// Workspaces to add to the scope.
    pub workspaces: Vec<String>,
    /// Rights to remove.
    pub remove: Vec<ResidentRight>,
    /// Workspaces to drop from the scope.
    pub drop_workspaces: Vec<String>,
    /// A shorter mandate deadline.
    pub deadline: Option<DateTime<Utc>>,
    /// The human's words behind a widening, verbatim.
    pub quote: Option<String>,
}

/// What one grant call did.
#[derive(Debug, Clone, serde::Serialize)]
pub struct ResidentGrantOutcome {
    /// `granted`, `requested`, `narrowed` or `unchanged`.
    pub outcome: &'static str,
    /// The authority record after the call.
    pub authority: ResidentAuthority,
    /// The grant request a non-operator widening raised or found open.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request: Option<DecisionRequest>,
    /// Whether that request already existed, so nothing was written.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub deduplicated: bool,
}

/// `orbit.resident.grant`: widen (as the operator, or as a grant request
/// for anyone else) or narrow a mandate's authority.
pub fn grant_resident_authority(
    rt: &Run,
    caller: &ResidentGrantCaller,
    params: ResidentGrantParams,
) -> Result<ResidentGrantOutcome, OrbitError> {
    rt.stored().ensure_coordination_task_write_permitted()?;
    let add = canonical_rights(&params.add);
    let workspaces = dedup_workspaces(&params.workspaces);
    let remove = canonical_rights(&params.remove);
    let drop_workspaces = dedup_workspaces(&params.drop_workspaces);
    let widening = !add.is_empty() || !workspaces.is_empty();
    let narrowing = !remove.is_empty() || !drop_workspaces.is_empty() || params.deadline.is_some();
    if widening && narrowing {
        return Err(invalid(
            "a grant either widens (add, workspaces) or narrows (remove, drop_workspaces, deadline), not both; make two calls",
        ));
    }
    if !widening && !narrowing {
        return Err(invalid(
            "name a change: add, workspaces, remove, drop_workspaces or deadline",
        ));
    }
    let task_id = params.task_id.trim().to_string();
    let writer = rt
        .base()
        .actor()
        .resolve_write_label(caller.agent.as_deref(), caller.model.as_deref())?;
    let operator = caller.is_native_operator(rt.base().env());
    let mut outcome = None;
    rt.stored()
        .stores()
        .tasks()
        .with_task_write_lock(&task_id, &mut || {
            let task = task::get_task(rt.stored(), &task_id)?;
            if !task.tags.iter().any(|tag| tag == RESIDENT_TAG) {
                return Err(invalid(format!(
                    "task {task_id} is not a resident mandate: tag it `{RESIDENT_TAG}` and attach {RESIDENT_MANDATE_ARTIFACT}"
                )));
            }
            let history = task::get_task_history(rt.stored(), &task_id)?;
            let authority = read_authority(&history)?;
            outcome = Some(if widening {
                if grant_mandate_ended(task.status, &history)? {
                    return Err(OrbitError::PolicyDenied(format!(
                        "task {task_id} has an ended mandate and takes no grant"
                    )));
                }
                let mandate = resident_mandate_from_artifact(rt.host(), &task_id)?
                    .map_err(|reason| invalid(format!("the mandate is not usable: {reason}")))?;
                ensure_grantable_workspaces(rt.stored(), &mandate, &workspaces)?;
                let add: Vec<ResidentRight> = add
                    .iter()
                    .copied()
                    .filter(|right| !authority.holds(*right))
                    .collect();
                let workspaces: Vec<String> = workspaces
                    .iter()
                    .filter(|workspace| !authority.covers(workspace))
                    .cloned()
                    .collect();
                if add.is_empty() && workspaces.is_empty() {
                    ResidentGrantOutcome {
                        outcome: "unchanged",
                        authority,
                        request: None,
                        deduplicated: false,
                    }
                } else if operator {
                    let entry = ResidentAuthorityEntry {
                        revision: authority.revision + 1,
                        at: Utc::now(),
                        by: writer.clone(),
                        via: RESIDENT_VIA_OPERATOR.to_string(),
                        added: add,
                        workspaces_added: workspaces,
                        quote: params
                            .quote
                            .clone()
                            .filter(|quote| !quote.trim().is_empty()),
                        ..Default::default()
                    };
                    let authority = append_resident_authority_change(
                        rt.stored(),
                        &task_id,
                        &authority,
                        entry,
                        None,
                    )?;
                    ResidentGrantOutcome {
                        outcome: "granted",
                        authority,
                        request: None,
                        deduplicated: false,
                    }
                } else {
                    raise_resident_grant_request(
                        rt,
                        &task,
                        authority,
                        ResidentGrantAsk {
                            add,
                            workspaces,
                            quote: params.quote.as_deref(),
                        },
                        caller,
                        &writer,
                    )?
                }
            } else {
                narrow_resident_authority(
                    rt.host(),
                    &task_id,
                    authority,
                    &remove,
                    &drop_workspaces,
                    params.deadline,
                    &writer,
                )?
            });
            Ok(())
        })?;
    outcome.ok_or_else(|| {
        OrbitError::Execution(format!("the grant on task {task_id} was not recorded"))
    })
}

fn narrow_resident_authority(
    rt: &Host,
    task_id: &str,
    authority: ResidentAuthority,
    remove: &[ResidentRight],
    drop_workspaces: &[String],
    deadline: Option<DateTime<Utc>>,
    writer: &str,
) -> Result<ResidentGrantOutcome, OrbitError> {
    let removed: Vec<ResidentRight> = remove
        .iter()
        .copied()
        .filter(|right| authority.holds(*right))
        .collect();
    let dropped: Vec<String> = drop_workspaces
        .iter()
        .filter(|workspace| authority.covers(workspace))
        .cloned()
        .collect();
    let mut mandate_write = None;
    if let Some(deadline) = deadline {
        let mut mandate = resident_mandate_from_artifact(rt, task_id)?
            .map_err(|reason| invalid(format!("the mandate is not usable: {reason}")))?;
        if mandate.deadline.is_some_and(|current| deadline >= current) {
            return Err(invalid(
                "`deadline` only shortens the mandate; a later deadline is an ordinary mandate edit of resident/mandate.json",
            ));
        }
        mandate.deadline = Some(deadline);
        let content = serde_json::to_vec_pretty(&mandate)
            .map_err(|error| OrbitError::Execution(format!("serialize mandate: {error}")))?;
        mandate_write = Some(TaskArtifact {
            path: RESIDENT_MANDATE_ARTIFACT.to_string(),
            content,
            media_type: "application/json".to_string(),
            created_by: None,
        });
    }
    if removed.is_empty() && dropped.is_empty() && mandate_write.is_none() {
        return Ok(ResidentGrantOutcome {
            outcome: "unchanged",
            authority,
            request: None,
            deduplicated: false,
        });
    }
    let entry = ResidentAuthorityEntry {
        revision: authority.revision + 1,
        at: Utc::now(),
        by: writer.to_string(),
        via: RESIDENT_VIA_NARROWING.to_string(),
        removed,
        workspaces_dropped: dropped,
        deadline,
        ..Default::default()
    };
    let authority =
        append_resident_authority_change(rt.stored(), task_id, &authority, entry, mandate_write)?;
    Ok(ResidentGrantOutcome {
        outcome: "narrowed",
        authority,
        request: None,
        deduplicated: false,
    })
}

/// Every workspace a widening adds must be one the mandate lists and one
/// this host serves: the current workspace or one its catalog resolves.
pub(in crate::app::resident) fn ensure_grantable_workspaces(
    rt: &Stored,
    mandate: &ResidentMandate,
    workspaces: &[String],
) -> Result<(), OrbitError> {
    for workspace in workspaces {
        if !mandate.covers_workspace(workspace) {
            return Err(invalid(format!(
                "workspace `{workspace}` is not in the mandate's workspaces; edit the mandate first, since the authority's scope stays inside them"
            )));
        }
        let current =
            workspace == &rt.base().workspace_id()? || workspace == &rt.base().workspace_label();
        let registered = current
            || rt.workspace_catalog().is_some_and(|catalog| {
                catalog
                    .resolve_scope(&WorkspaceScope::Selectors(vec![workspace.clone()]))
                    .is_ok_and(|targets| !targets.is_empty())
            });
        if !registered {
            return Err(invalid(format!(
                "workspace `{workspace}` is not registered on this owner host, so a resident here cannot be granted it"
            )));
        }
    }
    Ok(())
}

/// Append one authority change (and, for a deadline narrowing, the
/// rewritten mandate) and return the record as it then reads. The caller
/// holds the task's write lock.
pub(in crate::app::resident) fn append_resident_authority_change(
    rt: &Stored,
    task_id: &str,
    before: &ResidentAuthority,
    entry: ResidentAuthorityEntry,
    mandate_write: Option<TaskArtifact>,
) -> Result<ResidentAuthority, OrbitError> {
    let mut rights = before.rights.clone();
    rights.extend(entry.added.iter().copied());
    rights.retain(|right| !entry.removed.contains(right));
    let mut workspaces = before.workspaces.clone();
    for workspace in &entry.workspaces_added {
        if !workspaces.contains(workspace) {
            workspaces.push(workspace.clone());
        }
    }
    workspaces.retain(|workspace| !entry.workspaces_dropped.contains(workspace));
    let actor = entry.by.clone();
    let change = ResidentAuthorityChange {
        entry,
        rights: canonical_rights(&rights),
        workspaces,
    };
    rt.stores().task_records().update(
        task_id,
        TaskRecordUpdateParams {
            actor,
            append_history: vec![change.history_entry()],
            upsert_artifacts: mandate_write.into_iter().collect(),
            ..Default::default()
        },
    )?;
    read_authority(&task::get_task_history(rt, task_id)?)
}

pub(in crate::app::resident) fn read_authority(
    history: &[orbit_types::task::TaskHistoryEntry],
) -> Result<ResidentAuthority, OrbitError> {
    ResidentAuthority::from_history(history).map_err(|error| {
        OrbitError::Execution(format!(
            "the mandate's authority record is unreadable, so it cannot change: {error}"
        ))
    })
}

pub(in crate::app::resident) fn grant_mandate_ended(
    status: TaskStatus,
    history: &[TaskHistoryEntry],
) -> Result<bool, OrbitError> {
    Ok(resident_mandate_ended(status)
        || resident_control_from_history(history)
            .map_err(OrbitError::Execution)?
            .state
            == ResidentControlState::Ended)
}

fn dedup_workspaces(workspaces: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for workspace in workspaces {
        let workspace = workspace.trim();
        if !workspace.is_empty() && !out.iter().any(|seen| seen == workspace) {
            out.push(workspace.to_string());
        }
    }
    out
}

pub(super) fn invalid(message: impl Into<String>) -> OrbitError {
    OrbitError::InvalidInput(message.into())
}

/// The refusal for an answer that cannot apply to its request as it stands.
/// Nothing is applied and the request stays open.
pub(in crate::app::resident) fn not_applicable(why: String) -> OrbitError {
    OrbitError::decision_refused(
        DecisionRefusalCode::AnswerNotApplicable,
        format!("{why}; nothing was applied and the request stays open"),
    )
}

/// Refuse a `resident_authority` answer unless its request is bound to the
/// authority revision just read. `subject` names what changed in the
/// superseded refusal: `the authority` for a mandate, `resident.default_rights`
/// for the default-rights grant.
pub(in crate::app::resident) fn ensure_request_bound_to_authority(
    request: &DecisionRequest,
    authority: &ResidentAuthority,
    subject: &str,
) -> Result<(), OrbitError> {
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
                "{subject} changed since decision request `{}` was raised; nothing was applied",
                request.id
            ),
        ));
    }
    Ok(())
}
