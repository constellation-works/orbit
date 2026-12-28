//! An operator requeue of a task whose run published its own pull request.
//!
//! Such a run pushed and opened its PR through its pipeline steps, then either
//! failed completion and its failure handoff kept that PR open
//! (`review_completion_failure` or `landing_review_failure`), failed after a
//! final-recovery requeue preserved that PR (its handoff never runs), ended cancelled,
//! was held for a review decision, or completed into review with an open PR.
//! No `[BLOCKED]` PR receipt exists, so the failure-handoff requeue does not
//! apply. Explicit source repair can authorize source work separately under
//! fresh operator policy. A requeue resumes it exactly as a final-recovery
//! requeue would: it records the same publication-preservation record, and the
//! next run adopts the branch and PR, then validates it. Any fresh independent
//! review follows that run's selected review policy, which may be off.
//!
//! The requeue is admitted only while the publication is still what the run
//! recorded and ready to land. The failure-handoff receipt authenticates failed
//! runs settled through that handoff. When final recovery already requeued a
//! failed run's publication, such as after an expired `base_green` wait, the
//! receipt is absent; exactly one trusted, system-authored schema-v1
//! non-handoff preservation record for that run and its recorded `Requeued`
//! outcome stand in for it, and task history must still show the unchanged
//! specification. Task history also confirms the unchanged specification for
//! cancelled, held, or succeeded runs. A pending edit carried by the candidate
//! task counts as a change in every case. The checkpoints must authenticate the
//! PR as open and unmerged at the recorded head, and every required check on
//! that head must have passed (or the repository must confirm there are no
//! required checks).

use orbit_types::workflow::{DeliveryRefusal, FailureActivityCheckpoint};

use super::*;
use crate::app::run::TaskPort;
use crate::app::run::get_job_run_backend;
use crate::app::run::observe_job_run_resumable;
use crate::app::run::read_run_state;
use crate::app::task;
use crate::app::task::FinalRecoveryOutcome;
use crate::app::task::RunResumableCheck;
use crate::app::task::job_resume_command;
use crate::runtime::Host;
use crate::runtime::Run;

impl TaskPort<'_> {
    /// Whether `task`'s newest `task_pr_pipeline` run is a conclusively stopped
    /// held completion-retry successor of `task.job_run_id` that kept the bound
    /// run's pipeline publication (through `pr_failure_handoff` or a review
    /// decision hold), so a specification rewrite discards that publication
    /// instead of stranding on an ambiguity refusal.
    pub(crate) fn held_completion_retry_keeps_publication_impl(
        &self,
        task: &Task,
    ) -> Result<bool, OrbitError> {
        let rt = self.0;
        if !rt.stored().task_run_is_local(task) {
            return Ok(false);
        }
        let Some(bound_id) = task.job_run_id.as_deref() else {
            return Ok(false);
        };
        let Some(held) = self
            .newest_held_delivery_run(task)?
            .filter(|run| run.run_id != bound_id)
        else {
            return Ok(false);
        };
        if held_completion_retry_lineage(rt.stored(), &held, task, Some(bound_id))?.is_none() {
            return Ok(false);
        }
        if super::published_owner::held_for_review_decision(&held) {
            return Ok(true);
        }
        let Some(state) = read_run_state(rt.stored(), &held.run_id)? else {
            return Ok(false);
        };
        let Some(receipt) = state.failure_activity_checkpoint.as_ref() else {
            return Ok(false);
        };
        Ok(receipt.keeps_pipeline_publication())
    }

    /// Operator guidance when `final_recovery` on `run_id` is raising a decision
    /// for a task with a pipeline publication whose non-rewrite backlog return is
    /// already guaranteed to be refused locally (for instance, a terminal non-review
    /// hold such as `delivery_repair_dispatched` or `delivery_check_evidence_inconclusive`,
    /// or a run outside the bound publication lineage). Returns `None` when the
    /// run is still running in the bound lineage or when local requeue checks pass.
    pub(crate) fn unrequeueable_published_recovery_action_impl(
        &self,
        task: &Task,
        run_id: &str,
    ) -> Result<Option<task::PublicationAct>, OrbitError> {
        let rt = self.0;
        if !rt.stored().task_run_is_local(task) {
            return Ok(None);
        }
        let Some(bound_id) = task.job_run_id.as_deref() else {
            return Ok(None);
        };
        let Some(run) = get_job_run_backend(rt.stored(), run_id)? else {
            return Ok(None);
        };
        if run.state == JobRunState::Held {
            let Err(error) = escalated_publication_local_gate(rt, task) else {
                return Ok(None);
            };
            let in_lineage = bound_id == run_id
                || held_completion_retry_lineage(rt.stored(), &run, task, Some(bound_id))
                    .ok()
                    .flatten()
                    .is_some();
            let code = run.steps.last().and_then(|step| step.error_code.as_deref());
            let local_repair = read_run_state(rt.stored(), run_id)?
                .and_then(|state| super::publication::recorded_unpublished_completion_head(&state))
                .map(|head| format!(" (holding unpublished local repair `{head}`)"))
                .unwrap_or_default();
            let resumable_hold = matches!(
                code,
                Some(c)
                    if c == DeliveryRefusal::CheckEvidenceInconclusive.error_code()
                        || c == DeliveryRefusal::ForgeObservationUnavailable.error_code()
            );
            let (act, route) = if in_lineage && resumable_hold {
                let cmd = job_resume_command(run_id);
                (
                    "The run is held with its change and can be resumed. To continue with that \
                     change, press \"Run\" next to \"Resume\" on this task. Only if you want to \
                     start over, press \"Discard and re-implement\" on this task.",
                    format!(
                        "Run `{run_id}` is held{local_repair} and a requeue cannot adopt it ({error}). \
                     Resume it with `{cmd}`, or discard the candidate with \
                     `orbit task requeue {} --discard-candidate --reason \
                     '<why the candidate should be discarded>'`.",
                        task.id
                    ),
                )
            } else if in_lineage {
                (
                    "The run is held with a change that a new run cannot take over. To start \
                     over, press \"Discard and re-implement\" on this task. The change can also \
                     be repaired; the details say how.",
                    format!(
                        "Run `{run_id}` is held{local_repair} and cannot be requeued directly ({error}). \
                     Run explicit source repair on `{run_id}` (`orbit.run` action `resume` with \
                     `source_repair`), or discard the candidate with `orbit task requeue {} \
                     --discard-candidate --reason \
                     '<why the candidate should be discarded>'`.",
                        task.id
                    ),
                )
            } else {
                (
                    "The held run is not the one that opened this task's pull request. To start \
                     over, press \"Discard and re-implement\" on this task.",
                    format!(
                        "Run `{run_id}` is held outside the task's bound publication `{bound_id}` \
                     ({error}). Discard the candidate with `orbit task requeue {} \
                     --discard-candidate --reason '<why the candidate should be discarded>'` \
                     so a fresh delivery can start.",
                        task.id
                    ),
                )
            };
            return Ok(Some(task::PublicationAct {
                act,
                route,
                clear_recommendation: false,
            }));
        }
        if run.state == JobRunState::Failed && bound_id == run_id {
            let Err(error) = escalated_publication_local_gate_with(rt, task, None, true) else {
                return Ok(None);
            };
            let cmd = job_resume_command(run_id);
            let (act, route, clear_recommendation) = match observe_job_run_resumable(rt, run_id) {
                RunResumableCheck::Resumable => (
                    "The run failed without a handoff receipt keeping its pull request, so a \
                     requeue cannot adopt it, but the run can still be resumed with its change. \
                     To continue with that change, press \"Run\" next to \"Resume\" on this task. \
                     Only if you want to start over, press \"Discard and re-implement\" on this \
                     task.",
                    format!(
                        "Run `{run_id}` failed and a requeue cannot adopt it ({error}), but it \
                         can still be resumed from its checkpoints with `{cmd}` to continue with \
                         its existing candidate. Only if you want to start over, discard the \
                         candidate with `orbit task requeue {} --discard-candidate --reason \
                         '<why the candidate should be discarded>'`.",
                        task.id
                    ),
                    false,
                ),
                RunResumableCheck::Unavailable(why) => (
                    "The run failed without a handoff receipt keeping its pull request, and \
                     Orbit could not check without side effects whether it can be resumed. \
                     Inspect the run before discarding its change.",
                    format!(
                        "Run `{run_id}` failed and a requeue cannot adopt it ({error}); Orbit \
                         could not check without side effects whether `{cmd}` can resume it \
                         ({why}). Inspect the run before discarding the candidate with \
                         `orbit task requeue {} --discard-candidate --reason \
                         '<why the candidate should be discarded>'`.",
                        task.id
                    ),
                    true,
                ),
                RunResumableCheck::NotResumable(why) => (
                    "The run failed with a change that a new run cannot take over. To start \
                     over, press \"Discard and re-implement\" on this task.",
                    format!(
                        "Run `{run_id}` failed and cannot be requeued ({error}) or resumed \
                         ({why}). Discard the candidate with `orbit task requeue {} \
                         --discard-candidate --reason '<why the candidate should be discarded>'`.",
                        task.id
                    ),
                    false,
                ),
            };
            return Ok(Some(task::PublicationAct {
                act,
                route,
                clear_recommendation,
            }));
        }
        if run.state == JobRunState::Running && bound_id != run_id {
            let same_owner = run.retry_source_run_id.is_some()
                && read_run_state(rt.stored(), run_id)?.is_some_and(|state| {
                    state
                        .pipeline
                        .get("worktree")
                        .and_then(|v| v.get("job_run_id"))
                        .and_then(Value::as_str)
                        == Some(bound_id)
                });
            if !same_owner {
                return Ok(Some(task::PublicationAct {
                    act: "Another run still works on this task. Once it has stopped, press \
                          \"Discard and re-implement\" on this task to start over.",
                    route: format!(
                        "Run `{run_id}` does not descend from bound publication owner `{bound_id}`, so \
                     a requeue cannot adopt its candidate. Wait for `{run_id}` to stop (or cancel \
                     it with `orbit run cancel {run_id} --confirm`), then discard with `orbit task \
                     requeue {} --discard-candidate --reason \
                     '<why the candidate should be discarded>'`.",
                        task.id
                    ),
                    clear_recommendation: false,
                }));
            }
        }
        Ok(None)
    }
}

/// Check local escalated/pipeline publication requeue preconditions without
/// contacting remotes or the forge.
pub(crate) fn escalated_publication_local_gate(
    rt: &Run,
    task: &Task,
) -> Result<(String, JobRun), OrbitError> {
    let (source_id, source, _) = escalated_publication_local_gate_with(rt, task, None, false)?;
    Ok((source_id, source))
}

pub(crate) fn escalated_publication_local_gate_with(
    rt: &Run,
    task: &Task,
    history: Option<&[TaskHistoryEntry]>,
    observational: bool,
) -> Result<(String, JobRun, Option<Vec<String>>), OrbitError> {
    let (bound_id, bound_source) = stopped_failed_requeue_source_with(
        rt.stored(),
        task,
        "the task's publication belongs to another machine",
        "the task has no run whose publication it could resume",
        observational,
    )?;
    // When a held review-decision completion-retry successor (such as an
    // out-of-run auto-fix whose re-review rejected and raised a decision)
    // follows the bound publisher, the task remains bound to `bound_id` while
    // the held successor owns the newest state and any unpublished local repair.
    let (source_id, source, lineage, discard_since) =
        match TaskPort(rt).held_review_decision_completion_retry(task, &bound_id)? {
            Some((retry_id, retry, lineage)) => {
                super::published_owner::owner_source_identity_with(
                    rt.stored(),
                    &retry,
                    task,
                    observational,
                )?;
                let since = bound_source.created_at.min(retry.created_at);
                (retry_id, retry, Some(lineage), since)
            }
            None => {
                let since = bound_source.created_at;
                (bound_id, bound_source, None, since)
            }
        };
    super::published_owner::require_stopped_published_requeue_source(&source)?;
    let entries = task::given_or_read_history(rt.stored(), &task.id, history)?;
    if entries
        .iter()
        .any(|e| e.event == orbit_types::task::CANDIDATE_DISCARDED_EVENT && e.at >= discard_since)
    {
        return Err(refuse("an operator discarded this run's candidate"));
    }
    require_current_requeue_source(rt.stored(), task, &source, &source_id, &entries)?;
    let state = read_run_state(rt.stored(), &source_id)?
        .ok_or_else(|| refuse("source checkpoints missing"))?;
    // A failed run's failure handoff keeps its pull request with a receipt.
    // A run final recovery settled with a publication-preserving requeue
    // (such as a wait for the base to turn green) never runs that handoff;
    // its preservation record stands in for the receipt, and the unchanged
    // specification is checked below as for any run without one.
    let preserved_by_final_recovery = source.state == JobRunState::Failed
        && state.failure_activity_checkpoint.is_none()
        && super::published_owner::final_recovery_preserved_publication(&source_id, &entries)
        && task::recorded_final_recovery(rt.stored(), &task.id, &source_id)?
            == Some(FinalRecoveryOutcome::Requeued);
    if source.state == JobRunState::Failed && !preserved_by_final_recovery {
        let receipt = state.failure_activity_checkpoint.as_ref().ok_or_else(|| {
            refuse("the run's failure handoff recorded no receipt keeping its pull request")
        })?;
        validate_failure_handoff_receipt(receipt, &source_id, task)?;
    } else if let Some(receipt) = state
        .failure_activity_checkpoint
        .as_ref()
        .filter(|receipt| {
            receipt.activity_name == "pr_failure_handoff"
                && receipt.output.get("handoff_run_id").and_then(Value::as_str)
                    == Some(source_id.as_str())
        })
    {
        validate_failure_handoff_receipt(receipt, &source_id, task)?;
    } else {
        let stored = if observational {
            task::observe_task(rt.stored(), &task.id)?
        } else {
            task::get_task(rt.stored(), &task.id)?
        };
        if stored.spec_digest() != task.spec_digest()
            || entries
                .iter()
                .any(|entry| entry.at >= discard_since && entry.specification_edited())
        {
            return Err(refuse(format!(
                "the task specification changed after run `{source_id}` started, so its \
                     published pull request no longer implements this task"
            )));
        }
    }
    Ok((source_id, source, lineage))
}

/// Authenticate the PR `task`'s current run published through its own
/// pipeline steps, and return the preservation record a requeue appends with
/// the binding it resumes. Called before the task write lock, since it asks
/// the remote and the forge; nothing is written here.
pub(crate) fn escalated_publication_requeue_record_with(
    rt: &Run,
    task: &Task,
    history: Option<&[TaskHistoryEntry]>,
    observational: bool,
) -> Result<(TaskHistoryEntry, SourceRepairBinding), OrbitError> {
    let (source_id, source, lineage) =
        escalated_publication_local_gate_with(rt, task, history, observational).map_err(
            |error| {
                with_held_source_repair_route(task, error, || {
                    let bound_id = task.job_run_id.as_deref()?;
                    let held = TaskPort(rt).newest_held_delivery_run(task).ok()??;
                    (held.run_id == bound_id
                        || held_completion_retry_lineage(rt.stored(), &held, task, Some(bound_id))
                            .is_ok_and(|lineage| lineage.is_some()))
                    .then_some(held.run_id)
                })
            },
        )?;
    let (_, _, binding) = observe_escalated_publication_with(
        rt,
        source,
        task.clone(),
        lineage.as_deref(),
        history,
        observational,
    )?;
    require_green_required_checks(rt.host(), &binding, observational)?;
    let entry = published_owner_requeue_record_with(rt.host(), task, &source_id, observational)?
        .ok_or_else(|| refuse("the run's publication cannot be preserved"))?;
    Ok((entry, binding))
}

/// `error` naming the route that keeps the candidate when the requeue is
/// refused because a run is held: explicit source repair on the task's newest
/// held run in its bound lineage, which `held_run` names (the bound run
/// itself, or a held completion retry of it) [ORB-34198]. Any other refusal,
/// or no such run, keeps `error` as it is.
fn with_held_source_repair_route(
    task: &Task,
    error: OrbitError,
    held_run: impl FnOnce() -> Option<String>,
) -> OrbitError {
    let OrbitError::SourceRepairRunStateRefused { reason, message } = error else {
        return error;
    };
    let route = (reason == orbit_common::SourceRepairRunStateRefusal::NotStoppedFailed)
        .then(held_run)
        .flatten();
    let message = match route {
        Some(run_id) => format!(
            "{message}; to keep the candidate, repair it on the newest held run \
             `{run_id}`: `orbit tool run orbit.task.recover --input \
             '{{\"action\":\"resume_delivery\",\"id\":\"{}\",\"run_id\":\"{run_id}\",\
             \"diagnosis\":\"<cause and remaining work>\"}}'`",
            task.id
        ),
        None => message,
    };
    OrbitError::SourceRepairRunStateRefused { reason, message }
}

/// Refuse unless every required check on `binding`'s pull request has
/// passed on exactly its recorded head (or the repository configures no
/// required checks). Checks on another head describe a different
/// candidate, an empty rollup in a configured or unreadable repository
/// proves nothing, and a configured check the head never reported is not
/// green just because the reported ones are.
///
/// A forge that cannot report the checks at all gives no verdict on the
/// candidate: a verdict-bound `observational` read returns that failure as
/// itself rather than as a refusal.
fn require_green_required_checks(
    rt: &Host,
    binding: &SourceRepairBinding,
    observational: bool,
) -> Result<(), OrbitError> {
    let number = binding
        .pull_request
        .parse::<u64>()
        .map_err(|_| refuse("published pull request number is not exact"))?;
    let blockers = rt
        .task_pr_forge()
        .pull_request_blockers(&rt.base().paths().repo_root, number)
        .map_err(|error| {
            if observational {
                error
            } else {
                refuse(format!("required checks unreadable: {error}"))
            }
        })?
        .ok_or_else(|| {
            refuse(format!(
                "pull request #{number} is not open, or the forge cannot report its required \
                     checks"
            ))
        })?;
    if blockers.head_sha != binding.head_sha {
        return Err(refuse(format!(
            "the forge's required checks describe head {}, not the recorded head {}",
            blockers.head_sha, binding.head_sha
        )));
    }
    if blockers.conflicting {
        return Err(refuse(format!(
            "pull request #{number} conflicts with its base"
        )));
    }
    let unpublished_note = binding
        .candidate_head_sha
        .as_deref()
        .filter(|sha| *sha != binding.head_sha)
        .map(|local_head| {
            format!(
                "; run `{}` holds unpublished local repair `{local_head}` — carry it forward \
                 with explicit source repair (`orbit.run` action `resume` on `{}` with \
                 `source_repair`)",
                binding.source_run_id, binding.source_run_id
            )
        })
        .unwrap_or_default();
    if !blockers.failed_required_checks.is_empty() {
        return Err(refuse(format!(
            "required checks failed on the recorded head: {}{unpublished_note}",
            blockers.failed_required_checks.join(", ")
        )));
    }
    if !blockers.pending_required_checks.is_empty() {
        return Err(refuse(format!(
            "required checks have not finished on the recorded head: {}{unpublished_note}",
            blockers.pending_required_checks.join(", ")
        )));
    }
    if blockers.requires_status_checks.is_none() {
        // A ruleset the forge could not be asked about is an outage, not a
        // finding about the candidate: a verdict-bound read reports it as
        // itself, while ordinary requeue still fails closed below.
        if observational && let Some(failure) = &blockers.policy_read_failure {
            return Err(OrbitError::Execution(format!(
                "required check policy of pull request #{number} could not be read: {failure}"
            )));
        }
        return Err(refuse("required check policy is unreadable"));
    }
    if blockers.passed_required_checks.is_empty() && blockers.requires_status_checks != Some(false)
    {
        return Err(refuse(format!(
            "the recorded head reports no required check, so none has passed{unpublished_note}"
        )));
    }
    if !blockers.unreported_required_checks.is_empty() {
        return Err(refuse(format!(
            "required checks have not reported on the recorded head: {}{unpublished_note}",
            blockers.unreported_required_checks.join(", ")
        )));
    }
    Ok(())
}

fn validate_failure_handoff_receipt(
    receipt: &FailureActivityCheckpoint,
    source_id: &str,
    task: &Task,
) -> Result<(), OrbitError> {
    let output = &receipt.output;
    if !receipt.keeps_pipeline_publication()
        || field(output, "failed_step_id")? != receipt.failed_step_id
    {
        return Err(refuse(
            "the run's failure handoff did not keep its published pull request",
        ));
    }
    // A receipt written before it named its run and specification
    // cannot show the candidate still implements this task.
    if output.get("handoff_run_id").and_then(Value::as_str) != Some(source_id)
        || output.get("task_id").and_then(Value::as_str) != Some(task.id.as_str())
    {
        return Err(refuse(
            "the run's completion-failure receipt does not name this run and task",
        ));
    }
    let recorded = field(output, "task_spec_digest")?;
    if !task.spec_digest_matches(recorded) {
        return Err(refuse(format!(
            "the task specification changed after its run published pull request #{}, so that \
             candidate no longer implements this task",
            output["pr_number"].as_str().unwrap_or("?")
        )));
    }
    Ok(())
}
