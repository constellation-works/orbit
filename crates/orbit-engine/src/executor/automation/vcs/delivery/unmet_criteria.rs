//! An implementer's acceptance criteria handed off unmet or partly met.
//!
//! The implement step records the handoff's `unmet_criteria` as the task's
//! current report, and `complete_tasks` keeps a completion-authorized task in
//! `review` while that report names any criterion, so a person decides
//! instead of the run. A later handoff that reports every criterion met
//! clears an earlier report. A claimed leaf's handoff carries the list to its
//! owner, which records it on acceptance and holds an owner-policy landing.
//!
//! A `partial` criterion owed to post-handoff evidence does not hold when the
//! completing step observed that evidence on the head it landed: the step
//! records it met by the pipeline instead.

use chrono::Utc;
use orbit_common::OrbitError;
use orbit_types::task::{TaskComment, TaskHistoryEntry};
use orbit_types::workflow::{
    CONTRACT_REFUSAL_MARKER, CriteriaSettlement, DeferredSandboxValidation, MetByPipelineRecord,
    ObservedEvidence, POST_HANDOFF_EVIDENCE_FIELD, PR_COMPLETION_MUTATION_STARTED_EVENT,
    PostHandoffEvidence, UNMET_CRITERIA_FIELD, UNMET_CRITERIA_HELD_EVENT,
    UNMET_CRITERIA_MET_BY_PIPELINE_EVENT, UNMET_CRITERIA_REPORTED_EVENT, UnmetCriteriaReport,
    UnmetCriterion, is_claimed_run, unmet_criteria_hold_comment, unmet_criteria_hold_note,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::Path;

use crate::context::{HostEnvironment, RunLifecycle, TaskAutomationUpdate};
use crate::executor::automation::vcs::pr::answer::{
    RequiredChecksQuota, read_required_checks_with_policy,
};
use crate::executor::automation::vcs::pr::{DeliveryEvidence, ReadView};

const SYSTEM_ACTOR: &str = "system";

/// Hosted Bubblewrap test coverage verified on a pull request head before a
/// merge request was sent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::executor::automation::vcs) struct PreflightBubblewrap {
    pub(in crate::executor::automation::vcs) pr_number: String,
    pub(in crate::executor::automation::vcs) head_sha: String,
    pub(in crate::executor::automation::vcs) evidence: ObservedEvidence,
}

impl PreflightBubblewrap {
    pub(in crate::executor::automation::vcs) fn new(
        pr_number: impl Into<String>,
        head_sha: impl Into<String>,
        evidence: ObservedEvidence,
    ) -> Self {
        Self {
            pr_number: pr_number.into(),
            head_sha: head_sha.into(),
            evidence,
        }
    }

    pub(in crate::executor::automation::vcs) fn matches(
        &self,
        pr_number: &str,
        head_sha: &str,
    ) -> bool {
        self.pr_number == pr_number && self.head_sha.eq_ignore_ascii_case(head_sha)
    }
}

/// Record a successful implementer step's unmet criteria as the task's
/// current report. `Ok(Some)` is the recorded, non-empty list, which replaces
/// the field in the step's output; `Ok(None)` means the handoff reports every
/// criterion met; `Err` is the step's failure message.
///
/// A claimed leaf cannot write its owner's task history, so it only checks
/// the list: its handoff carries the list to the owner, which records the
/// report when it accepts the handoff.
pub(crate) fn record_implementer_unmet_criteria<H: RunLifecycle + ?Sized>(
    host: &H,
    run_id: &str,
    input: &Value,
    output: &Value,
) -> Result<Option<Vec<UnmetCriterion>>, String> {
    let unmet = UnmetCriterion::from_output(output).map_err(refusal)?;
    check_named_base_ci_tests(host, input, &unmet)?.map_err(refusal)?;
    if unmet.iter().any(|entry| !entry.bubblewrap_tests.is_empty()) {
        // The deferral boundary has already replaced this field with its own derivation.
        let deferred = output
            .get("deferred_sandbox_validation")
            .and_then(|record| {
                serde_json::from_value::<DeferredSandboxValidation>(record.clone()).ok()
            });
        if unmet
            .iter()
            .flat_map(|entry| &entry.bubblewrap_tests)
            .any(|test| {
                deferred
                    .as_ref()
                    .is_none_or(|record| !record.bubblewrap_tests.contains(test))
            })
        {
            return Err(refusal(
                "a Bubblewrap criterion names a test without a verified nested-sandbox deferral"
                    .into(),
            ));
        }
    }
    if is_claimed_run(input) {
        return Ok((!unmet.is_empty()).then_some(unmet));
    }
    let Some(task_id) = input.get("task_id").and_then(Value::as_str) else {
        if unmet.is_empty() {
            return Ok(None);
        }
        return Err(refusal(format!(
            "`{UNMET_CRITERIA_FIELD}` needs the step's `task_id`"
        )));
    };
    if unmet.is_empty() {
        // Clear only an outstanding report. Failing to read one leaves any
        // earlier report standing, which keeps the task in review: the safe
        // direction, so it never fails the step.
        match host.get_task_history(task_id) {
            Ok(history) if !matches!(UnmetCriteriaReport::current(&history), Ok(None)) => {}
            Ok(_) => return Ok(None),
            Err(error) => {
                tracing::warn!(
                    task_id,
                    %error,
                    "unmet criteria: history unreadable; report not cleared"
                );
                return Ok(None);
            }
        }
    }
    let report = UnmetCriteriaReport {
        run_id: run_id.to_string(),
        criteria: unmet.clone(),
    };
    let note = serde_json::to_string(&report)
        .map_err(|error| format!("encode `{UNMET_CRITERIA_FIELD}`: {error}"))?;
    host.apply_task_automation_update(
        task_id,
        TaskAutomationUpdate {
            append_history: vec![
                TaskHistoryEntry::new(Utc::now(), SYSTEM_ACTOR, UNMET_CRITERIA_REPORTED_EVENT)
                    .with_note(Some(note)),
            ],
            ..TaskAutomationUpdate::default()
        },
    )
    .map_err(|error| format!("record `{UNMET_CRITERIA_FIELD}` on task {task_id}: {error}"))?;
    Ok((!unmet.is_empty()).then_some(unmet))
}

/// Check that every base CI test `unmet` names is one the task's acceptance
/// criteria name. The inner result is the defect; the outer error means the
/// task could not be read. A list that names no such test reads no task. A
/// claimed leaf reads the owner's task.
pub(crate) fn check_named_base_ci_tests<H: RunLifecycle + ?Sized>(
    host: &H,
    input: &Value,
    unmet: &[UnmetCriterion],
) -> Result<Result<(), String>, String> {
    if unmet.iter().all(|entry| entry.base_ci_tests().is_empty()) {
        return Ok(Ok(()));
    }
    let Some(task_id) = input.get("task_id").and_then(Value::as_str) else {
        return Ok(Err(format!(
            "`{UNMET_CRITERIA_FIELD}` needs the step's `task_id`"
        )));
    };
    let task = host.get_task(task_id).map_err(|error| {
        format!("read task {task_id} to check `{UNMET_CRITERIA_FIELD}`: {error}")
    })?;
    Ok(UnmetCriterion::check_named_tests(
        unmet,
        &task.acceptance_criteria,
    ))
}

/// Weigh `task_id`'s current unmet-criteria report against the post-handoff
/// evidence the completing step `observed` on the landed head: whether it
/// must stay in `review` despite a completion authorization, and which
/// `partial` criteria the evidence met. An unreadable report holds.
pub(crate) fn unmet_criteria_settlement<H: RunLifecycle + ?Sized>(
    host: &H,
    task_id: &str,
    observed: &[ObservedEvidence],
) -> Result<CriteriaSettlement, OrbitError> {
    Ok(UnmetCriteriaReport::settle(
        &host.get_task_history(task_id)?,
        observed,
    ))
}

/// The post-handoff evidence kinds the current reports of `task_ids` are
/// owed to, so a step reads only evidence some criterion waits on. A task
/// whose history or report is unreadable contributes none: it holds anyway.
pub(crate) fn owed_evidence_kinds<H: RunLifecycle + ?Sized>(
    host: &H,
    task_ids: &[String],
) -> Vec<PostHandoffEvidence> {
    let mut kinds: Vec<_> = task_ids
        .iter()
        .filter_map(|task_id| host.get_task_history(task_id).ok())
        .filter_map(|history| UnmetCriteriaReport::current(&history).ok().flatten())
        .flat_map(|report| report.owed_kinds())
        .collect();
    kinds.sort_unstable();
    kinds.dedup();
    kinds
}

/// Record on `task_id` the `partial` criteria the pipeline met with the
/// evidence they were owed to. A resumed run that already recorded the same
/// record records nothing again.
pub(crate) fn record_met_by_pipeline<H: RunLifecycle + ?Sized>(
    host: &H,
    task_id: &str,
    record: &MetByPipelineRecord,
) -> Result<(), OrbitError> {
    let note = record.note();
    let history = host.get_task_history(task_id)?;
    if history
        .iter()
        .rev()
        .find(|entry| entry.event == UNMET_CRITERIA_MET_BY_PIPELINE_EVENT)
        .is_some_and(|entry| entry.note.as_deref() == Some(note.as_str()))
    {
        return Ok(());
    }
    host.apply_task_automation_update(
        task_id,
        TaskAutomationUpdate {
            append_history: vec![
                TaskHistoryEntry::new(
                    Utc::now(),
                    SYSTEM_ACTOR,
                    UNMET_CRITERIA_MET_BY_PIPELINE_EVENT,
                )
                .with_note(Some(note)),
            ],
            ..TaskAutomationUpdate::default()
        },
    )
}

/// Record the hold on `task_id`: a comment and an
/// [`UNMET_CRITERIA_HELD_EVENT`] history entry. A resumed run that already
/// recorded the same reason records nothing again.
pub(crate) fn record_unmet_criteria_hold<H: RunLifecycle + ?Sized>(
    host: &H,
    task_id: &str,
    run_id: &str,
    reason: &str,
) -> Result<(), OrbitError> {
    let note = unmet_criteria_hold_note(reason, run_id);
    let history = host.get_task_history(task_id)?;
    if history
        .iter()
        .rev()
        .find(|entry| entry.event == UNMET_CRITERIA_HELD_EVENT)
        .is_some_and(|entry| entry.note.as_deref() == Some(note.as_str()))
    {
        return Ok(());
    }
    let now = Utc::now();
    host.apply_task_automation_update(
        task_id,
        TaskAutomationUpdate {
            append_comments: vec![TaskComment {
                actor: None,
                at: now,
                by: SYSTEM_ACTOR.to_string(),
                message: unmet_criteria_hold_comment(reason, run_id),
                operation_id: None,
            }],
            append_history: vec![
                TaskHistoryEntry::new(now, SYSTEM_ACTOR, UNMET_CRITERIA_HELD_EVENT)
                    .with_note(Some(note)),
            ],
            ..TaskAutomationUpdate::default()
        },
    )
}

/// Recover preflight Bubblewrap coverage persisted on `PR_COMPLETION_MUTATION_STARTED_EVENT`
/// when a completion invocation recovers an uncertain merge at the exact verified head.
pub(in crate::executor::automation::vcs) fn completion_preflight_bubblewrap<
    H: RunLifecycle + ?Sized,
>(
    host: &H,
    task_ids: &[String],
    pr_number: &str,
    head_sha: Option<&str>,
) -> Option<PreflightBubblewrap> {
    let head_sha = head_sha?;
    task_ids.iter().find_map(|task_id| {
        let history = host.get_task_history(task_id).ok()?;
        history.iter().rev().find_map(|entry| {
            if entry.event != PR_COMPLETION_MUTATION_STARTED_EVENT || entry.by != SYSTEM_ACTOR {
                return None;
            }
            let note: Value = serde_json::from_str(entry.note.as_deref()?).ok()?;
            if note.get("pr_number").and_then(Value::as_str) != Some(pr_number)
                || !note
                    .get("head_sha")
                    .and_then(Value::as_str)
                    .is_some_and(|sha| sha.eq_ignore_ascii_case(head_sha))
            {
                return None;
            }
            extract_bubblewrap_evidence(&note, pr_number, head_sha)
        })
    })
}

/// Recover preflight Bubblewrap coverage persisted on `intent_id`'s `claim_merge_intent`
/// entry when landing recovers an uncertain merge at the exact verified head.
pub(in crate::executor::automation::vcs) fn intent_preflight_bubblewrap<
    H: RunLifecycle + ?Sized,
>(
    host: &H,
    task_id: &str,
    intent_id: &str,
    pr_number: &str,
    head_sha: Option<&str>,
) -> Option<PreflightBubblewrap> {
    find_claim_merge_intent_bubblewrap(host, task_id, pr_number, head_sha, |recorded_id| {
        recorded_id == intent_id
    })
}

/// Recover preflight Bubblewrap coverage persisted on any `claim_merge_intent`
/// entry of `handoff_id` matching `(pr_number, head_sha)`.
pub(in crate::executor::automation::vcs) fn landing_preflight_bubblewrap<
    H: RunLifecycle + ?Sized,
>(
    host: &H,
    task_id: &str,
    handoff_id: &str,
    pr_number: &str,
    head_sha: Option<&str>,
) -> Option<PreflightBubblewrap> {
    let base_intent = format!("{handoff_id}:{pr_number}");
    let retry_prefix = format!("{base_intent}:");
    find_claim_merge_intent_bubblewrap(host, task_id, pr_number, head_sha, |recorded_id| {
        recorded_id == base_intent || recorded_id.starts_with(&retry_prefix)
    })
}

fn find_claim_merge_intent_bubblewrap<H: RunLifecycle + ?Sized>(
    host: &H,
    task_id: &str,
    pr_number: &str,
    head_sha: Option<&str>,
    matches_intent: impl Fn(&str) -> bool,
) -> Option<PreflightBubblewrap> {
    let head_sha = head_sha?;
    let history = host.get_task_history(task_id).ok()?;
    history.iter().rev().find_map(|entry| {
        if entry.event != "claim_merge_intent" {
            return None;
        }
        let (recorded_intent_id, resolved, proof): (String, bool, String) =
            serde_json::from_str(entry.note.as_deref()?).ok()?;
        if resolved || !matches_intent(&recorded_intent_id) {
            return None;
        }
        let value: Value = serde_json::from_str(&proof).ok()?;
        let recorded_pr = value.get("pull_request").and_then(|v| {
            v.as_u64()
                .map(|n| n.to_string())
                .or_else(|| v.as_str().map(ToOwned::to_owned))
        })?;
        let recorded_head = value.get("head").and_then(Value::as_str)?;
        if recorded_pr != pr_number || !recorded_head.eq_ignore_ascii_case(head_sha) {
            return None;
        }
        extract_bubblewrap_evidence(&value, pr_number, head_sha)
    })
}

fn extract_bubblewrap_evidence(
    value: &Value,
    pr_number: &str,
    head_sha: &str,
) -> Option<PreflightBubblewrap> {
    let list: Vec<ObservedEvidence> =
        serde_json::from_value(value.get(POST_HANDOFF_EVIDENCE_FIELD)?.clone()).ok()?;
    let evidence = list
        .into_iter()
        .find(|item| item.kind == PostHandoffEvidence::BubblewrapTests)?;
    Some(PreflightBubblewrap::new(pr_number, head_sha, evidence))
}

/// The post-handoff evidence a step observed by verifying pull request
/// `delivered` merged: always [`PostHandoffEvidence::Merged`], and
/// [`PostHandoffEvidence::RequiredChecks`] when a report of `task_ids` is owed
/// to it and a fresh read shows every required check passed on the merged
/// head. Base CI after the merge is not observed here.
pub(in crate::executor::automation::vcs) fn landed_pull_request_evidence<
    H: HostEnvironment + RunLifecycle + ?Sized,
>(
    host: &H,
    view: &ReadView<'_>,
    workspace_path: &Path,
    delivered: &DeliveryEvidence,
    task_ids: &[String],
    preflight: Option<&PreflightBubblewrap>,
) -> Vec<ObservedEvidence> {
    let pr_number = delivered.pr_number();
    let head = delivered.head_sha();
    let mut observed = vec![ObservedEvidence::new(
        PostHandoffEvidence::Merged,
        match head {
            Some(head) => format!(
                "pull request #{pr_number} merged head {head} as {}",
                delivered.merge_commit()
            ),
            None => format!(
                "pull request #{pr_number} merged as {}",
                delivered.merge_commit()
            ),
        },
    )];
    if let Some(head) = head {
        let owed = owed_evidence_kinds(host, task_ids);
        let matching_preflight = preflight
            .filter(|seen| {
                seen.matches(pr_number, head)
                    && seen.evidence.kind == PostHandoffEvidence::BubblewrapTests
            })
            .map(|seen| seen.evidence.clone());
        if owed.contains(&PostHandoffEvidence::RequiredChecks) {
            let checks = required_checks_evidence(
                view,
                workspace_path,
                pr_number,
                head,
                false,
                RequiredChecksQuota::Ordinary,
            )
            .or_else(|| {
                matching_preflight.as_ref().map(|_| {
                    ObservedEvidence::new(
                        PostHandoffEvidence::RequiredChecks,
                        format!("pull request #{pr_number} required checks passed on head {head}"),
                    )
                })
            });
            if let Some(checks) = checks {
                observed.push(checks);
            }
        }
        if owed.contains(&PostHandoffEvidence::BubblewrapTests) {
            let coverage = matching_preflight.or_else(|| {
                bubblewrap_evidence(
                    host,
                    view,
                    workspace_path,
                    pr_number,
                    head,
                    RequiredChecksQuota::Ordinary,
                )
            });
            if let Some(coverage) = coverage {
                observed.push(coverage);
            }
        }
    }
    observed
}

fn bubblewrap_evidence<H: HostEnvironment + ?Sized>(
    host: &H,
    view: &ReadView<'_>,
    workspace: &Path,
    pr: &str,
    head: &str,
    quota: RequiredChecksQuota,
) -> Option<ObservedEvidence> {
    required_checks_evidence(view, workspace, pr, head, true, quota)?;
    let final_pass = match quota {
        RequiredChecksQuota::Ordinary => false,
        RequiredChecksQuota::FinalPass => true,
    };
    match host.hosted_bubblewrap_tests(workspace, pr.parse().ok()?, head, final_pass) {
        Ok(coverage) => coverage,
        Err(error) => {
            tracing::warn!(pr, %error, "could not verify hosted Linux Bubblewrap test passes");
            None
        }
    }
}

/// If any current partial needs hosted Bubblewrap coverage, require it before
/// sending a merge pinned to that head. Ordinary completion policy is unchanged.
pub(in crate::executor::automation::vcs) fn require_bubblewrap_before_merge<
    H: HostEnvironment + RunLifecycle + ?Sized,
>(
    host: &H,
    view: &ReadView<'_>,
    workspace: &Path,
    pr: &str,
    head: Option<&str>,
    task_ids: &[String],
) -> Result<Option<ObservedEvidence>, OrbitError> {
    let reports: Vec<_> = task_ids
        .iter()
        .filter_map(|id| {
            let history = host.get_task_history(id).ok()?;
            UnmetCriteriaReport::current_unmet(&history).ok().flatten()
        })
        .filter(|report| {
            report
                .owed_kinds()
                .contains(&PostHandoffEvidence::BubblewrapTests)
        })
        .collect();
    if reports.is_empty() {
        return Ok(None);
    }
    let reason = || {
        OrbitError::PolicyDenied(format!(
            "required checks and the deferred Bubblewrap tests must pass on pull request #{pr} head {}",
            head.unwrap_or("(unavailable)"),
        ))
    };
    let coverage = head
        .and_then(|head| {
            bubblewrap_evidence(
                host,
                view,
                workspace,
                pr,
                head,
                RequiredChecksQuota::FinalPass,
            )
        })
        .ok_or_else(reason)?;
    let anticipated = [
        coverage,
        ObservedEvidence::new(PostHandoffEvidence::Merged, ""),
        ObservedEvidence::new(PostHandoffEvidence::RequiredChecks, ""),
    ];
    if reports
        .iter()
        .any(|report| report.settle_with(&anticipated).hold.is_some())
    {
        return Err(reason());
    }
    let [coverage, ..] = anticipated;
    Ok(Some(coverage))
}

/// [`PostHandoffEvidence::RequiredChecks`] when the base branch's configured
/// required-check policy is known and non-empty, every configured check is
/// present in `head`'s rollup, and every required check on `head` passed. An
/// explicit success passes even after a failed run; a skipped or neutral check
/// passes only when complete history shows it never failed on this head. A
/// failed read, an unknown or empty policy, a missing configured check, a
/// different head, or any check not passed observes nothing, so the criterion
/// keeps holding.
fn required_checks_evidence(
    view: &ReadView<'_>,
    workspace_path: &Path,
    pr_number: &str,
    head: &str,
    explicitly_passed: bool,
    quota: RequiredChecksQuota,
) -> Option<ObservedEvidence> {
    let required =
        match read_required_checks_with_policy(view, workspace_path, pr_number, quota, None) {
            Ok(required) => required,
            Err(error) => {
                tracing::warn!(
                    pr_number,
                    %error,
                    "unmet criteria: required checks unreadable; an owed criterion keeps holding"
                );
                return None;
            }
        };
    let Some(configured) = required.configured.as_deref() else {
        tracing::warn!(
            pr_number,
            "unmet criteria: required-check policy unknown; an owed criterion keeps holding"
        );
        return None;
    };
    let passed = !configured.is_empty() && required.complete_pass(head, explicitly_passed);
    passed.then(|| {
        let names = required
            .checks
            .iter()
            .map(|check| check.display_name())
            .collect::<Vec<_>>()
            .join(", ");
        ObservedEvidence::new(
            PostHandoffEvidence::RequiredChecks,
            format!("pull request #{pr_number} required checks passed on head {head}: {names}"),
        )
    })
}

fn refusal(reason: String) -> String {
    format!(
        "{CONTRACT_REFUSAL_MARKER}: {reason}. List each acceptance criterion the handoff does \
         not fully meet as `{{\"criterion\": N, \"status\": \"unmet\"|\"partial\", \"reason\": ...}}`, \
         adding `\"owed_to\"` only to a partial criterion owed to post-handoff evidence, and \
         `\"base_ci\"` only when that is `base_ci`."
    )
}
