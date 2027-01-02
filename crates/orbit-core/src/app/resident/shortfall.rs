//! A resident's move of a task to `done`, judged under the task's write
//! lock: a task held in review on its implementer's unmet-criteria report is
//! done only through the `accept_shortfall` right, which accepts each held,
//! partly met criterion of a landed task with a reason and a follow-up.

use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_common::governance::operation::OperationVerb;
use orbit_common::governance::task::TaskVerb;
use orbit_types::identity::is_automation_actor;
use orbit_types::record::{EffectiveStatus, Notice, NoticeKind, resident_notice_key_prefix};
use orbit_types::task::{NO_AUTO_APPROVE_TAG, Task, TaskHistoryEntry, TaskStatus};
use orbit_types::workflow::{
    CriterionShortfall, ResidentCheckpoint, ResidentCheckpointRefusalCode, ResidentCycleGrant,
    ResidentRight, SHORTFALL_DEFERRAL_ACTION_KIND, ShortfallAcceptance, ShortfallAcceptedNote,
    UNMET_CRITERIA_HELD_EVENT, UnmetCriteriaReport, UnmetCriterion,
};
use serde_json::{Value, json};
use std::collections::BTreeSet;

use super::guard::{ResidentActionTicket, grant_covers_workspace, refused, require_right};
use crate::app::notice::list_notices;
use crate::app::notice::{NoticeListFilter, NoticeStatusFilter, ResidentNoticeClient};
use crate::app::run::current_review_hold;
use crate::app::task;
use crate::app::task::ShortfallAcceptanceRecord;
use crate::app::task::pilot::configured_hold_tag;
use crate::runtime::Run;
use crate::runtime::Stored;
use crate::unit::sweep_filing::landed_task_commit;

/// The `orbit.task.update` field that carries a resident's acceptance of a
/// held task's partly met criteria.
pub(super) const ACCEPT_SHORTFALL_FIELD: &str = "accept_shortfall";

/// Tags that keep a task's shortfall with the operator whatever the
/// mandate's rights. The workspace's `workflow.approval_hold_tags` add to
/// them, and an emptied setting takes none of them away.
const SHORTFALL_EXCLUDED_TAGS: [&str; 4] =
    [NO_AUTO_APPROVE_TAG, "breaking-change", "security", "design"];

/// Summary of an unmet-criteria hold on a `review` task, used by attention
/// and resident shortfall checks.
pub(crate) struct PartialShortfallHoldStatus {
    pub(crate) report_run_id: String,
    pub(crate) summary: String,
    pub(crate) criteria: Vec<UnmetCriterion>,
    pub(crate) partial_only: bool,
    pub(crate) landed_commit: Option<String>,
    pub(crate) excluded: bool,
    pub(crate) held_at: Option<DateTime<Utc>>,
}

impl PartialShortfallHoldStatus {
    /// Whether a cycle holding `accept_shortfall` in this workspace can settle
    /// this hold.
    pub(crate) fn is_eligible(&self) -> bool {
        self.partial_only && self.landed_commit.is_some() && !self.excluded
    }

    /// Whether post-merge evidence can discharge every held criterion, so that
    /// settling the merged task clears the hold. A criterion it cannot
    /// discharge (`unmet`, `base_ci`, or no `owed_to`) keeps the hold for the
    /// shortfall to be accepted through the claim.
    pub(crate) fn merge_can_discharge(&self) -> bool {
        self.criteria
            .iter()
            .all(|criterion| criterion.dischargeable_by().is_some())
    }
}

/// One landed partial-criteria hold that a cycle holding `accept_shortfall` can
/// settle.
pub(super) struct EligiblePartialHold {
    pub(super) task_id: String,
    pub(super) report_run_id: String,
    pub(super) landed_commit: String,
    pub(super) criteria: Vec<UnmetCriterion>,
}

/// Evaluates partial-criteria holds (`unmet_criteria_held`), brief entries,
/// checkpoint deferral requirements and deferral warns against a [`Run`].
pub(crate) struct ShortfallHolds<'a>(pub(crate) &'a Run);

impl ShortfallHolds<'_> {
    /// Inspect `task` and its `history` for a current `unmet_criteria_held` hold.
    /// Returns `None` when `task` is not held in `review` on an unmet-criteria
    /// report, `Some(Err(reason))` when the report is unreadable, or `Some(Ok(...))`
    /// with its partial-only, landed and excluded status.
    pub(crate) fn assess(
        &self,
        task: &Task,
        history: &[TaskHistoryEntry],
    ) -> Option<Result<PartialShortfallHoldStatus, String>> {
        if task.status != TaskStatus::Review {
            return None;
        }
        let report = match UnmetCriteriaReport::current_hold(history) {
            Ok(Some(report)) => report,
            Ok(None) => return None,
            Err(reason) => return Some(Err(reason)),
        };
        let partial_only = report
            .criteria
            .iter()
            .all(|criterion| criterion.status == CriterionShortfall::Partial);
        let landed_commit = landed_task_commit(self.0, &task.id);
        let hold_tags = self.0.base().approval_hold_tags();
        let excluded = shortfall_excluded_tag(hold_tags, &task.tags).is_some();
        let held_at = history
            .iter()
            .rev()
            .find(|entry| {
                entry.event == UNMET_CRITERIA_HELD_EVENT && is_automation_actor(&entry.by)
            })
            .map(|entry| entry.at);
        let summary = report.summary();
        Some(Ok(PartialShortfallHoldStatus {
            report_run_id: report.run_id,
            summary,
            criteria: report.criteria,
            partial_only,
            landed_commit,
            excluded,
            held_at,
        }))
    }

    /// Eligible partial-criteria holds in the workspace when `grant` holds
    /// `accept_shortfall` and covers this workspace.
    pub(super) fn eligible(
        &self,
        grant: &ResidentCycleGrant,
    ) -> Result<Vec<EligiblePartialHold>, OrbitError> {
        if grant.observe_only || !grant.rights.contains(&ResidentRight::AcceptShortfall) {
            return Ok(Vec::new());
        }
        if !grant_covers_workspace(self.0.stored(), grant)? {
            return Ok(Vec::new());
        }
        let hold_tags = self.0.base().approval_hold_tags();
        let mut holds = Vec::new();
        for task in self.0.stored().task().metadata()? {
            if task.status != TaskStatus::Review
                || shortfall_excluded_tag(hold_tags, &task.tags).is_some()
            {
                continue;
            }
            let history = task::get_task_history(self.0.stored(), &task.id)?;
            if current_review_hold(self.0.stored(), &task, &history)?.is_some() {
                continue;
            }
            if let Some(Ok(status)) = self.assess(&task, &history)
                && status.is_eligible()
                && let Some(landed_commit) = status.landed_commit
            {
                holds.push(EligiblePartialHold {
                    task_id: task.id,
                    report_run_id: status.report_run_id,
                    landed_commit,
                    criteria: status.criteria,
                });
            }
        }
        holds.sort_by(|left, right| left.task_id.cmp(&right.task_id));
        Ok(holds)
    }

    /// The brief's `shortfall_holds`: eligible landed partial-criteria holds this
    /// cycle's `accept_shortfall` right can settle, with consecutive deferral
    /// counts and whether a warn is already open.
    pub(super) fn brief_entries(
        &self,
        mandate_id: &str,
        grant: &ResidentCycleGrant,
        observed: &[&ResidentCheckpoint],
        notices: &[Notice],
    ) -> Result<Vec<Value>, OrbitError> {
        let holds = self.eligible(grant)?;
        if holds.is_empty() {
            return Ok(Vec::new());
        }
        let threshold = self
            .0
            .base()
            .settings()
            .resident_shortfall_deferral_warn_cycles() as usize;
        let home = self.0.base().workspace_id()?;
        Ok(holds
            .into_iter()
            .map(|hold| {
                let consecutive_deferrals =
                    consecutive_shortfall_deferrals(observed, &hold.task_id);
                let warn_open =
                    open_shortfall_warn(notices, &home, mandate_id, &hold.task_id).is_some();
                json!({
                    "task_id": hold.task_id,
                    "report_run_id": hold.report_run_id,
                    "landed_commit": hold.landed_commit,
                    "criteria": hold.criteria,
                    "consecutive_deferrals": consecutive_deferrals,
                    "warn_threshold": threshold,
                    "warn_open": warn_open,
                })
            })
            .collect())
    }

    /// Refuse a checkpoint from a cycle holding `accept_shortfall` that neither
    /// settles an eligible partial hold nor records a `shortfall-deferral`
    /// action with a reason for it. Runs before acquiring the mandate task lock.
    pub(super) fn validate_deferrals(
        &self,
        mandate_id: &str,
        checkpoint: &ResidentCheckpoint,
    ) -> Result<(), OrbitError> {
        if matches!(
            checkpoint.outcome.as_str(),
            "incomplete" | "ended" | "handoff"
        ) {
            return Ok(());
        }
        let history = task::get_task_history(self.0.stored(), mandate_id)?;
        let Some(grant) = super::due::cycle_grant(&history, &checkpoint.cycle) else {
            return Ok(());
        };
        let eligible = self.eligible(&grant)?;
        if eligible.is_empty() {
            return Ok(());
        }
        let deferred: BTreeSet<&str> = checkpoint
            .actions
            .iter()
            .filter(|action| action.kind == SHORTFALL_DEFERRAL_ACTION_KIND)
            .map(|action| action.subject.as_str())
            .collect();
        let missing: Vec<&str> = eligible
            .iter()
            .map(|hold| hold.task_id.as_str())
            .filter(|task_id| !deferred.contains(task_id))
            .collect();
        if !missing.is_empty() {
            return Err(OrbitError::resident_checkpoint_refused(
                ResidentCheckpointRefusalCode::ResidentRecordInvalid,
                Some("actions".to_string()),
                format!(
                    "resident_record_invalid: eligible partial-criteria hold(s) {} were not \
                     settled under `accept_shortfall`; settle each or record a \
                     `{SHORTFALL_DEFERRAL_ACTION_KIND}` entry in `actions` with `subject` and \
                     a non-empty `ref` reason",
                    missing.join(", ")
                ),
            ));
        }
        Ok(())
    }

    /// After a checkpoint is accepted, post one warn per deferred task whose
    /// consecutive deferral streak has reached
    /// `resident.shortfall_deferral_warn_cycles`, unless a warn is already open or
    /// was already posted for the current streak.
    pub(super) fn maybe_post_warns(
        &self,
        mandate_id: &str,
        cycle_id: &str,
        run_id: &str,
    ) -> Result<(), OrbitError> {
        let history = task::get_task_history(self.0.stored(), mandate_id)?;
        let Some(grant) = super::due::cycle_grant(&history, cycle_id) else {
            return Ok(());
        };
        if grant.observe_only || !grant.rights.contains(&ResidentRight::AcceptShortfall) {
            return Ok(());
        }
        let comments = task::get_task_comments(self.0.stored(), mandate_id)?;
        let synthesized = super::step::synthesized_cycles(mandate_id, &comments);
        let observed: Vec<(DateTime<Utc>, ResidentCheckpoint)> =
            super::due::checkpoints_with_times(mandate_id, &comments)
                .into_iter()
                .filter(|(_, checkpoint)| {
                    checkpoint.outcome != "unchanged"
                        && !synthesized.contains(checkpoint.cycle.as_str())
                })
                .collect();
        let Some((_, current)) = observed
            .iter()
            .rev()
            .find(|(_, checkpoint)| checkpoint.cycle == cycle_id)
        else {
            return Ok(());
        };
        let deferrals: Vec<(&str, &str)> = current
            .actions
            .iter()
            .filter(|action| action.kind == SHORTFALL_DEFERRAL_ACTION_KIND)
            .map(|action| {
                (
                    action.subject.as_str(),
                    action.reference.as_deref().unwrap_or_default(),
                )
            })
            .collect();
        if deferrals.is_empty() {
            return Ok(());
        }
        let threshold = self
            .0
            .base()
            .settings()
            .resident_shortfall_deferral_warn_cycles() as usize;
        let home = self.0.base().workspace_id()?;
        let notices = list_notices(
            self.0.stored(),
            &NoticeListFilter {
                status: NoticeStatusFilter::All,
                limit: None,
                ..Default::default()
            },
        )?
        .notices;
        for (task_id, reason) in deferrals {
            let mut streak = 0usize;
            let mut streak_first_at = None;
            for (at, checkpoint) in observed.iter().rev() {
                if has_shortfall_deferral(checkpoint, task_id) {
                    streak += 1;
                    streak_first_at = Some(*at);
                } else {
                    break;
                }
            }
            if streak < threshold {
                continue;
            }
            if open_shortfall_warn(&notices, &home, mandate_id, task_id).is_some() {
                continue;
            }
            let dedupe_key = shortfall_warn_dedupe_key(mandate_id, task_id);
            let already_posted_in_streak = notices.iter().any(|notice| {
                notice.workspace.id == home
                    && notice.dedupe_key == dedupe_key
                    && streak_first_at.is_some_and(|start| notice.opened_at >= start)
            });
            if already_posted_in_streak || streak > threshold {
                continue;
            }
            if let Err(error) = ResidentNoticeClient(self.0.host()).post_shortfall_warn(
                mandate_id,
                run_id,
                task_id,
                &dedupe_key,
                streak,
                reason,
            ) {
                tracing::warn!(
                    mandate_id,
                    task_id,
                    cycle_id,
                    %error,
                    "failed to post resident shortfall deferral warn"
                );
            }
        }
        Ok(())
    }
}

/// First excluded tag on `tags` that keeps a task's shortfall with the
/// operator, if any.
fn shortfall_excluded_tag<'a>(hold_tags: &[String], tags: &'a [String]) -> Option<&'a str> {
    SHORTFALL_EXCLUDED_TAGS
        .into_iter()
        .find(|excluded| tags.iter().any(|tag| tag.trim() == *excluded))
        .or_else(|| configured_hold_tag(hold_tags, tags))
}

fn shortfall_warn_dedupe_key(mandate_id: &str, task_id: &str) -> String {
    format!(
        "{}warn:shortfall-{}",
        resident_notice_key_prefix(mandate_id),
        task_id.to_ascii_lowercase()
    )
}

fn has_shortfall_deferral(checkpoint: &ResidentCheckpoint, task_id: &str) -> bool {
    checkpoint
        .actions
        .iter()
        .any(|action| action.kind == SHORTFALL_DEFERRAL_ACTION_KIND && action.subject == task_id)
}

fn consecutive_shortfall_deferrals(observed: &[&ResidentCheckpoint], task_id: &str) -> usize {
    observed
        .iter()
        .rev()
        .take_while(|checkpoint| has_shortfall_deferral(checkpoint, task_id))
        .count()
}

fn open_shortfall_warn<'a>(
    notices: &'a [Notice],
    home_workspace_id: &str,
    mandate_id: &str,
    task_id: &str,
) -> Option<&'a Notice> {
    let prefix = resident_notice_key_prefix(mandate_id);
    let key = shortfall_warn_dedupe_key(mandate_id, task_id);
    notices.iter().find(|notice| {
        notice.kind == NoticeKind::Warn
            && notice.status == EffectiveStatus::Open
            && notice.workspace.id == home_workspace_id
            && notice.dedupe_key.starts_with(&prefix)
            && (notice.dedupe_key == key
                || notice
                    .linked_task
                    .as_ref()
                    .is_some_and(|linked| linked.id == task_id)
                || notice
                    .evidence
                    .iter()
                    .any(|evidence| evidence.kind == "task" && evidence.value.trim() == task_id))
    })
}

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
    if let Some(tag) = shortfall_excluded_tag(rt.base().approval_hold_tags(), &task.tags) {
        return Err(refuse(format!(
            "it carries the `{tag}` tag, which keeps its shortfall with the operator"
        )));
    }
    if !grant_covers_workspace(rt, grant)? {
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
