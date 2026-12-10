//! A resident's move of a task to `done`, judged under the task's write
//! lock: a task held in review on its implementer's unmet-criteria report is
//! done only through the `accept_shortfall` right, which accepts each held,
//! partly met criterion of a landed task with a reason and a follow-up.

use orbit_common::OrbitError;
use orbit_common::governance::operation::OperationVerb;
use orbit_common::governance::task::TaskVerb;
use orbit_types::task::{NO_AUTO_APPROVE_TAG, Task, TaskStatus};
use orbit_types::workflow::{
    ResidentRight, ShortfallAcceptance, ShortfallAcceptedNote, UnmetCriteriaReport,
};
use serde_json::Value;
use std::collections::BTreeSet;

use super::guard::{
    ResidentActionTicket, canonical_workspace_ids, refused, require_right, resident_workspace_ids,
};
use crate::app::task;
use crate::app::task::ShortfallAcceptanceRecord;
use crate::runtime::Stored;

/// The `orbit.task.update` field that carries a resident's acceptance of a
/// held task's partly met criteria.
pub(super) const ACCEPT_SHORTFALL_FIELD: &str = "accept_shortfall";

/// Tags that keep a task's shortfall with the operator whatever the
/// mandate's rights.
const SHORTFALL_EXCLUDED_TAGS: [&str; 4] =
    [NO_AUTO_APPROVE_TAG, "breaking-change", "security", "design"];

/// Check a resident's move of the locked `task` to `done`, and return the
/// acceptance to record with it.
///
/// A task held in review on its implementer's unmet-criteria report (or an
/// unreadable one) is done only by waiving those criteria, so a call that
/// accepts nothing is refused. A call that accepts is admitted only with
/// the `accept_shortfall` right, for a `review` task in a covered workspace
/// carrying none of [`SHORTFALL_EXCLUDED_TAGS`], whose current report a
/// completion held it on names only partly met criteria, each accepted
/// once with a reason and a follow-up task or `none` with a reason, and
/// whose latest delivery landed. Every refusal is `resident_right_refused`
/// naming the failed condition.
pub(super) fn resident_task_done_audit(
    ticket: &ResidentActionTicket,
    rt: &Stored,
    task: &Task,
    accept_shortfall: Option<&Value>,
    landed_commit: &dyn Fn(&str) -> Option<String>,
) -> Result<Option<ShortfallAcceptanceRecord>, OrbitError> {
    let grant = ticket.update_grant().ok_or_else(|| {
        OrbitError::Execution("resident task update is missing its admission grant".into())
    })?;
    let id = task.id.as_str();
    let history = task::get_task_history(rt, id)?;
    let Some(accept_shortfall) = accept_shortfall else {
        if task.status == TaskStatus::Review
            && let Some(reason) = UnmetCriteriaReport::hold_reason(&history)
        {
            return Err(refused(
                "resident_right_refused",
                format!(
                    "task `{id}` is {reason}; moving it to done waives those criteria, which \
                     needs the `accept_shortfall` right and an `{ACCEPT_SHORTFALL_FIELD}` entry \
                     per held criterion"
                ),
            ));
        }
        return Ok(None);
    };
    require_right(
        grant,
        TaskVerb::Update.tool_name(),
        ResidentRight::AcceptShortfall,
    )?;
    let refuse = |condition: String| {
        refused(
            "resident_right_refused",
            format!("`{ACCEPT_SHORTFALL_FIELD}` refused for task `{id}`: {condition}"),
        )
    };
    if task.status != TaskStatus::Review {
        return Err(refuse(format!(
            "it is `{}`, not held in review",
            task.status
        )));
    }
    if let Some(tag) = SHORTFALL_EXCLUDED_TAGS
        .iter()
        .find(|excluded| task.tags.iter().any(|tag| tag.trim() == **excluded))
    {
        return Err(refuse(format!(
            "it carries the `{tag}` tag, which keeps its shortfall with the operator"
        )));
    }
    let covered = grant
        .workspaces
        .iter()
        .flat_map(|selector| resident_workspace_ids(rt, selector))
        .collect::<BTreeSet<_>>();
    if canonical_workspace_ids(rt.base())?.is_disjoint(&covered) {
        return Err(refuse(format!(
            "workspace `{}` is not one the cycle's grant covers",
            rt.base().workspace_label()
        )));
    }
    let report = UnmetCriteriaReport::current_hold(&history)
        .map_err(&refuse)?
        .ok_or_else(|| {
            refuse("no completion holds it in review on its implementer's report".to_string())
        })?;
    let acceptances = ShortfallAcceptance::from_input(accept_shortfall).map_err(&refuse)?;
    ShortfallAcceptance::check_against(&report, &acceptances).map_err(&refuse)?;
    for acceptance in &acceptances {
        let Some(follow_up) = acceptance.follow_up_task() else {
            continue;
        };
        let criterion = acceptance.criterion;
        if follow_up == id {
            return Err(refuse(format!(
                "criterion {criterion} names the task itself as its follow-up"
            )));
        }
        match task::get_task(rt, follow_up) {
            Ok(_) => {}
            Err(OrbitError::NotFound { .. }) => {
                return Err(refuse(format!(
                    "criterion {criterion} follow-up task `{follow_up}` does not exist"
                )));
            }
            Err(error) => return Err(error),
        }
    }
    let landed_commit = landed_commit(id).ok_or_else(|| {
        refuse(
            "its latest delivery has not landed: no merged commit is recorded in its delivery \
             evidence"
                .to_string(),
        )
    })?;
    let note = ShortfallAcceptedNote {
        action_key: ticket.resident_action_key().to_string(),
        report_run_id: report.run_id,
        landed_commit,
        criteria: acceptances,
    };
    let comment = note.comment();
    let note = serde_json::to_string(&note).map_err(|error| {
        OrbitError::Execution(format!("serialize shortfall acceptance: {error}"))
    })?;
    Ok(Some(ShortfallAcceptanceRecord { note, comment }))
}
