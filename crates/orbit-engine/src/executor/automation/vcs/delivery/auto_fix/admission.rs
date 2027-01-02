use orbit_common::OrbitError;
use orbit_types::workflow::{
    DeliveryRefusal, PrAutoFixAttempt, PrAutoFixBlocker, PrAutoFixDecision, PrAutoFixHeadFailure,
    PrAutoFixSharedRepair, RunCompletion, run_completion,
};
use serde_json::Value;
use std::collections::BTreeSet;

use super::verdict;
use crate::context::{PrAutoFixAdmission, PrAutoFixRequest, ReviewGate, RunLifecycle};
use crate::executor::automation::input::input_string_field;
use crate::executor::automation::vcs::commit::retry_lineage::repair_ledger_runs;

/// What an auto-fix run may do, read once per completion step.
pub(in crate::executor::automation::vcs::delivery) struct AutoFix {
    pub(in crate::executor::automation::vcs::delivery) run_id: String,
    /// Current execution and authenticated retry ancestors, never siblings.
    pub(super) ledger_runs: BTreeSet<String>,
    pub(in crate::executor::automation::vcs::delivery) task_ids: Vec<String>,
    allowed_crews: Value,
    /// `--complete` was granted too: completion may merge once mergeable.
    merge_authorized: bool,
}

impl AutoFix {
    /// `Some` when the step's input carries `auto_fix: true`.
    pub(in crate::executor::automation::vcs::delivery) fn from_input<H: RunLifecycle + ?Sized>(
        host: &H,
        input: &Value,
        task_ids: &[String],
        batch_id: &str,
    ) -> Result<Option<Self>, OrbitError> {
        if input.get("auto_fix").and_then(Value::as_bool) != Some(true) {
            return Ok(None);
        }
        let run_id = input_string_field(input, "run_id").unwrap_or_else(|| batch_id.to_string());
        let ledger_runs = repair_ledger_runs(host, &run_id)?;
        Ok(Some(Self {
            run_id,
            ledger_runs,
            task_ids: task_ids.to_vec(),
            allowed_crews: input.get("allowed_crews").cloned().unwrap_or(Value::Null),
            merge_authorized: run_completion(input) == Some(RunCompletion::Done),
        }))
    }

    /// Repair only: never request a merge or complete a task.
    pub(in crate::executor::automation::vcs::delivery) fn watch_only(&self) -> bool {
        !self.merge_authorized
    }

    pub(in crate::executor::automation::vcs::delivery) fn primary_task(
        &self,
    ) -> Result<&str, OrbitError> {
        self.task_ids
            .iter()
            .min()
            .map(String::as_str)
            .ok_or_else(|| {
                OrbitError::Execution(
                    "auto_fix: the pull request names no task to keep its repair ledger on"
                        .to_string(),
                )
            })
    }
}

/// An admitted repair, or the other pull request's repair that covers it.
pub(super) enum CheckAdmission {
    Repair(PrAutoFixAttempt),
    Shared(PrAutoFixSharedRepair),
}

/// Ask the host to admit one repair of the failed checks `failure` reads on
/// `head_sha`. Every refusal is a stop with its diagnostics.
pub(super) fn admit_checks<H: ReviewGate + ?Sized>(
    host: &H,
    auto_fix: &AutoFix,
    pr_number: &str,
    head_sha: &str,
    failure: Option<&PrAutoFixHeadFailure>,
    landed_repair_applied: bool,
) -> Result<CheckAdmission, OrbitError> {
    request(
        host,
        &PrAutoFixRequest {
            run_id: auto_fix.run_id.clone(),
            task_ids: auto_fix.task_ids.clone(),
            pr_number: pr_number.to_string(),
            head_sha: head_sha.to_string(),
            blocker: PrAutoFixBlocker::FailedChecks,
            allowed_crews: auto_fix.allowed_crews.clone(),
            failure: failure.cloned(),
            landed_repair_applied,
        },
    )
}

/// Ask the host to admit one repair of `head_sha`, returning the attempt
/// the repair runs as. Every refusal is a stop with its diagnostics.
pub(in crate::executor::automation::vcs::delivery) fn admit<H: ReviewGate + ?Sized>(
    host: &H,
    auto_fix: &AutoFix,
    pr_number: &str,
    head_sha: &str,
    blocker: PrAutoFixBlocker,
) -> Result<PrAutoFixAttempt, OrbitError> {
    let admitted = request(
        host,
        &PrAutoFixRequest {
            run_id: auto_fix.run_id.clone(),
            task_ids: auto_fix.task_ids.clone(),
            pr_number: pr_number.to_string(),
            head_sha: head_sha.to_string(),
            blocker,
            allowed_crews: auto_fix.allowed_crews.clone(),
            failure: None,
            landed_repair_applied: false,
        },
    )?;
    match admitted {
        CheckAdmission::Repair(attempt) => Ok(attempt),
        // The host shares a repair only for a failure it was given.
        CheckAdmission::Shared(_) => Err(verdict::stopped(
            pr_number,
            "the host shared a repair for a request that names no failed check",
        )),
    }
}

fn request<H: ReviewGate + ?Sized>(
    host: &H,
    request: &PrAutoFixRequest,
) -> Result<CheckAdmission, OrbitError> {
    let PrAutoFixRequest {
        pr_number,
        head_sha,
        blocker,
        ..
    } = request;
    let blocker = *blocker;
    let (decision, source_repairs) = match host.admit_pr_auto_fix(request)? {
        PrAutoFixAdmission::Refused(reason) => return Err(verdict::stopped(pr_number, &reason)),
        PrAutoFixAdmission::Shared(shared) => return Ok(CheckAdmission::Shared(shared)),
        PrAutoFixAdmission::Decided {
            decision,
            source_repairs,
        } => (decision, source_repairs),
    };
    match decision {
        PrAutoFixDecision::Admit(attempt) | PrAutoFixDecision::Continue(attempt) => {
            tracing::info!(
                pr_number,
                head_sha,
                blocker = blocker.as_str(),
                attempt = attempt.attempt,
                budget = attempt.budget,
                crew = %attempt.crew,
                crew_source = %attempt.crew_source,
                "auto_fix: repair admitted"
            );
            Ok(CheckAdmission::Repair(attempt))
        }
        PrAutoFixDecision::Duplicate(previous) => {
            let remedy = if blocker == PrAutoFixBlocker::FailedChecks {
                ". If that run is still running, let it finish; once it ends (including held \
                 without step_failure_recovery), starting a new authorized delivery run on the \
                 same head with step_failure_recovery configured admits another repair attempt \
                 while per-PR budget remains, or repair and publish a new head and start a new \
                 delivery attempt. Exhausting the per-PR budget fails the run"
            } else {
                ""
            };
            Err(verdict::hold_auto_fix_stop(
                verdict::stopped(
                    pr_number,
                    &format!(
                        "a {} repair was already admitted for head {head_sha} as attempt {} of {} by \
                         run {}, and that head is still the one blocked{remedy}",
                        blocker.as_str(),
                        previous.attempt,
                        previous.budget,
                        previous.run_id
                    ),
                ),
                DeliveryRefusal::RepairDispatched,
            ))
        }
        PrAutoFixDecision::Exhausted(attempts) => {
            let watcher_evidence = attempts
                .iter()
                .map(|attempt| {
                    format!(
                        "{} on {} by run {} with crew '{}'",
                        attempt.blocker.as_str(),
                        attempt.head_sha,
                        attempt.run_id,
                        attempt.crew
                    )
                })
                .collect::<Vec<_>>()
                .join("; ");
            let total = attempts.len().saturating_add(source_repairs as usize);
            Err(verdict::stopped(
                pr_number,
                &format!(
                    "auto_fix_budget_exhausted: its {total} repairs are spent ({source_repairs} source-repair reservations; watcher attempts: {watcher_evidence})"
                ),
            ))
        }
    }
}
