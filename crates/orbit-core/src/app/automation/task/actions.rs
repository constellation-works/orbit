//! Task/job adapters retain existing creation and evidence provenance boundaries.

use chrono::{DateTime, Utc};
use orbit_automation::delivery::evidence::{EvidenceFacts, MIN_RATIONALE_CHARS};
use orbit_automation::delivery::{ActionOutcome, digest, evidence};
use orbit_automation::{AutomationError, DeferredReason};
use orbit_common::{NotFoundKind, OrbitError};
use orbit_engine::WORKFLOW_RUN_FAILED_EVENT;
use orbit_types::task::{
    CrewSource, DERIVED_EXECUTION_SUMMARY_PREFIX, Task, TaskHistoryEntry, TaskStatus,
};
use orbit_types::workflow::automation::*;
use orbit_types::workflow::{AutoTaskDefinition, JobRunState};
use std::collections::BTreeMap;
use std::ops::ControlFlow;

use crate::app::automation::AutomationAutoTaskPort;
use crate::app::automation::for_each_workspace_consumer_state;
use crate::app::automation::minted_review_crew;
use crate::app::automation::source::Source;
use crate::app::automation::source::is_batch_mismatch;
use crate::app::port::AutomationAutoTask;
use crate::app::run::RunOwnerLiveness;
use crate::app::run::run_owner_liveness;
use crate::app::run::show_job_run;
use crate::app::run::show_job_run_observed;
use crate::app::task;
use crate::runtime::Run;
use crate::runtime::Stored;
use crate::runtime::run_input::recorded_task_ids;

/// [ORB-15186] Settlement reason for a review task that closed while its
/// agent had persisted no execution summary of its own.
const REVIEW_WITHOUT_EXECUTION_SUMMARY: &str = "review_closed_without_execution_summary";

const RECEIPT_LIMIT: usize = 100;

pub(crate) fn mint(
    runtime: &Run,
    definition: &AutoTaskDefinition,
    attempt: &BatchAttempt,
) -> Result<String, OrbitError> {
    let mut params = AutomationAutoTask(runtime.host()).auto_task_mint_task_params(definition)?;
    // [ORB-13896] After-landing review is reviewed by `workflow.purpose_crews.review`,
    // one crew drawn per batch when it is a pool [ORB-15195], from the members
    // whose executor can run under the task's `os:` tags.
    if let Some(crew) = minted_review_crew(runtime, definition, attempt)? {
        params.crew = Some(crew);
        params.crew_source = Some(CrewSource::Other(orbit_config::REVIEW_CREW_KEY.to_string()));
    }

    let invalid = |e: serde_json::Error| OrbitError::InvalidInput(e.to_string());
    let frozen_input = serde_json::to_string_pretty(attempt).map_err(invalid)?;
    let evidence_template = serde_json::to_string_pretty(
        &orbit_types::workflow::automation::evidence_template(attempt),
    )
    .map_err(invalid)?;

    params.description.push_str(&format!(
        "\n\nFrozen automation input (inspect these exact revisions):\n```json\n{frozen_input}\n```\nSubmit versioned coverage evidence as {COVERAGE_ARTIFACT} with orbit.task.artifact action put. Examination, including findings, must be complete before setting examination_complete=true. Task completion alone does not certify coverage."
    ));
    params.description.push_str(&format!(
        "\n\nGive every frozen delivery one delivery_examinations entry. Its examined_paths is an array of path strings, and its skipped_paths is an array of {{\"path\": ..., \"reason\": ...}} objects. Together they must be exactly the paths `git diff --name-only --no-renames <before.commit> <after.commit>` lists for that delivery. Its verdict is \"clean\" or {{\"findings\": [\"<finding task ID>\", ...]}}, and its rationale (at least {MIN_RATIONALE_CHARS} characters, different for each delivery) says why the verdict holds for that change. Persist an execution summary of what you examined: a review whose agent records none leaves its batch owed."
    ));
    if attempt.batch.security.is_some() {
        params.description.push_str(
            "\n\nSecurity coverage contract: complete the `security` object in automation-coverage.json with the exact frozen `base` and `head`, every host-classified `affected_boundaries` entry, `boundary_evidence` (naming the security `property`, `examined_paths`, `supporting_evidence`, and `status`: \"verified\", \"finding_filed\", or \"gap\"), `unresolved_gaps`, `decision` (\"clean\", \"findings_recorded\", \"incomplete\", \"skipped\", or \"failed\"), `follow_up_owners`, and `commit_coverage`. A skipped, failed, incomplete, stale, or gap-carrying review never advances security coverage. File confirmed security findings only as private Orbit tasks and never expose undisclosed finding details in public CI output.",
        );
    }
    params.description.push_str(&format!(
        "\n\nEvidence template (replace action_id with this task ID and fill actual checks/findings):\n```json\n{evidence_template}\n```"
    ));

    // A reissued attempt examines obligations an earlier action left unpaid, so
    // the new task names that action instead of appearing unrelated to it.
    if let Some(reissue) = &attempt.reissue {
        let replaced = reissue
            .from_action_id
            .as_deref()
            .unwrap_or("an unadmitted claim");
        params.description.push_str(&format!(
            "\n\nThis action was reissued by {} on {}: {replaced} closed without accepted coverage evidence. Reason: {}. The obligations above are unchanged; coverage still requires evidence from this task's assigned executor.",
            reissue.by,
            reissue.at.to_rfc3339(),
            reissue.reason
        ));
    }

    task::add_task_with_options(
        runtime,
        params,
        task::TaskAddOptions {
            action_key: Some(&attempt.action_key),
            ..Default::default()
        },
    )
    .map(|(task, _)| task.id)
}

/// The admitted task's outcome as settlement sees it.
pub(crate) fn outcome(
    runtime: &Run,
    source: &Source<'_>,
    attempt: &BatchAttempt,
) -> Result<ActionOutcome, AutomationError> {
    task_outcome(runtime, source, attempt, true)
}

/// `settling` also requires the agent's own execution summary. Without it,
/// this is the evidence alone, which lets delivery derive a summary from
/// coverage the batch would otherwise accept.
fn task_outcome(
    runtime: &Run,
    source: &Source<'_>,
    attempt: &BatchAttempt,
    settling: bool,
) -> Result<ActionOutcome, AutomationError> {
    let Some(id) = attempt.action_id.as_deref() else {
        return Ok(ActionOutcome::Pending);
    };

    let task = match task::get_task(runtime.stored(), id) {
        Ok(task) => task,
        Err(OrbitError::NotFound {
            kind: NotFoundKind::Task,
            ..
        }) => {
            return Ok(ActionOutcome::Failed {
                retryable: true,
                reason: "task_deleted_without_accepted_evidence".into(),
            });
        }
        Err(error) => return Err(error.into()),
    };
    let stopped = task.status.is_terminal() || blocked_run_stopped(runtime.stored(), &task)?;
    let artifact = task::get_task_artifact(runtime.stored(), id, COVERAGE_ARTIFACT)?;

    if let Some(artifact) = artifact {
        let manifest = task::get_task_artifact_manifest(runtime.stored(), id)?;
        let provenance = manifest.iter().find(|file| file.path == COVERAGE_ARTIFACT);

        if let Some(provenance) = provenance {
            let owner = evidence_owner(runtime, &task, &provenance.sha256)?;
            let verified = source_verified(source, &attempt.batch)?;
            // Commit ids alone can be produced without reading anything. A
            // closed review whose agent wrote no summary is that stamp; an
            // open one may still write it.
            if settling && agent_summary_missing(&task) {
                return Ok(if stopped {
                    ActionOutcome::Failed {
                        retryable: true,
                        reason: REVIEW_WITHOUT_EXECUTION_SUMMARY.into(),
                    }
                } else {
                    ActionOutcome::Pending
                });
            }
            return Ok(ActionOutcome::Evidence(EvidenceFacts {
                bytes: artifact.content,
                reference: format!("task:{id}/artifacts/{COVERAGE_ARTIFACT}"),
                submitted_by: owner
                    .clone()
                    .unwrap_or_else(|| provenance.created_by.clone()),
                artifact_digest: provenance.sha256.clone(),
                authorized: owner.is_some(),
                source_verified: verified,
                action_stopped: stopped,
                changed_paths: changed_paths(source, &attempt.batch, verified)?,
            }));
        }
    }

    // A closed task with no evidence is the same unevidenced stop as one with
    // invalid evidence: coverage stays owed and the retry budget applies.
    if stopped {
        return Ok(ActionOutcome::Failed {
            retryable: true,
            reason: "task_closed_without_accepted_evidence".into(),
        });
    }

    Ok(ActionOutcome::Pending)
}

/// [F2026-10-694] A frozen review whose executor exits early with a
/// declared `incomplete_*` failure ends its run `failed`, which blocks the
/// task rather than closing it. Task-terminal alone therefore never proved
/// the action stopped: settlement saw the retained incomplete evidence as
/// still replaceable and held the batch `admitted` forever, so the bounded
/// retry over the same frozen batch never fired. A task blocked by its own
/// coupled run's failure is that proof — the block is written only at run
/// terminalization, after final recovery settled, and a blocked task admits
/// no executor that could still submit evidence for that run. Cancellation,
/// timeout, interruption and holds keep their existing explicit-recovery
/// paths and are not proven stopped here.
///
/// Terminalization writes the same `workflow_run_failed` block for a
/// `timeout` and a `cancelled` run, so the history match alone cannot tell
/// them from `failed`; a local run's own state decides. A timed-out run is
/// resumed, which re-admits this task, and a retry minted meanwhile would
/// review the same batch twice. Run ids are machine-local and that block is
/// written only for the local run, so a foreign run has no state to read and
/// the history match stands alone.
fn blocked_run_stopped(runtime: &Stored, task: &Task) -> Result<bool, AutomationError> {
    if task.status != TaskStatus::Blocked {
        return Ok(false);
    }
    let Some(run_id) = task.job_run_id.as_deref() else {
        return Ok(false);
    };
    if !blocked_by_failed_run(&task::get_task_history(runtime, &task.id)?, run_id) {
        return Ok(false);
    }
    if !runtime.task_run_is_local(task) {
        return Ok(true);
    }
    match show_job_run_observed(runtime, run_id) {
        Ok(run) => Ok(run.state == JobRunState::Failed),
        Err(OrbitError::NotFound {
            kind: NotFoundKind::JobRun,
            ..
        }) => Ok(false),
        Err(error) => Err(error.into()),
    }
}

/// Whether the task's latest status transition is the block its coupled
/// run's failure wrote (`WORKFLOW_RUN_FAILED_EVENT` attributed to `run_id`
/// through `transition_run_id`, the typed decision). Only the latest
/// transition counts: a later move — a requeue, a resume, an operator's
/// block — supersedes the failure's block. Shared by every reader that asks
/// whether a run's failure is what blocks its task.
pub(crate) fn blocked_by_failed_run(history: &[TaskHistoryEntry], run_id: &str) -> bool {
    history
        .iter()
        .rev()
        .find(|entry| entry.to_status.is_some())
        .is_some_and(|entry| {
            entry.event == WORKFLOW_RUN_FAILED_EVENT
                && entry.to_status == Some(TaskStatus::Blocked)
                && entry.transition_run_id() == Some(run_id)
        })
}

/// [ORB-14837] The coverage evidence task `task_id` submitted as a delivery
/// automation action, when settlement accepts or would accept it: a stored
/// receipt names the task, or the admitted attempt that names it holds an
/// `automation-coverage.json` that passes the same validation settlement
/// applies, checked against existing refs without fetching. Anything else,
/// including incomplete or mismatched evidence, is `None`. Settlement also
/// requires the agent's own execution summary, which this does not, so a
/// summary derived from this evidence still leaves the batch owed.
pub(crate) fn accepted_action_coverage(
    runtime: &Run,
    task_id: &str,
    now: DateTime<Utc>,
) -> Result<Option<CoverageEvidence>, OrbitError> {
    let Some(machine) = runtime.stored().automation_machine_identity() else {
        return Ok(None);
    };
    let prefix = format!("{machine}/{}/", runtime.base().workspace_id()?);
    let store = runtime.stored().sqlite_store()?;
    let result = for_each_workspace_consumer_state(
        &prefix,
        |after, limit| {
            store
                .read()
                .and_then(|snapshot| snapshot.automation().states_page(&prefix, after, limit))
        },
        |state| &state.consumer,
        |state| {
            let accepted = match state
                .active
                .as_ref()
                .filter(|attempt| attempt.action_id.as_deref() == Some(task_id))
            {
                Some(attempt) => validated_evidence(runtime, attempt, now)?,
                None => store
                    .read()
                    .and_then(|snapshot| {
                        snapshot
                            .automation()
                            .receipts(&state.consumer, RECEIPT_LIMIT)
                    })?
                    .into_iter()
                    .find(|receipt| receipt.action_id == task_id)
                    .map(|receipt| receipt.evidence),
            };
            match accepted {
                Some(bytes) => serde_json::from_slice(&bytes)
                    .map(ControlFlow::Break)
                    .map_err(|error| OrbitError::Store(format!("accepted coverage: {error}"))),
                None => Ok(ControlFlow::Continue(())),
            }
        },
    )?;
    Ok(result.break_value())
}

/// Bytes settlement would accept for `attempt` now. Unverifiable evidence is
/// not acceptance, so a deferral here is `None`, never an error.
fn validated_evidence(
    runtime: &Run,
    attempt: &BatchAttempt,
    now: DateTime<Utc>,
) -> Result<Option<Vec<u8>>, OrbitError> {
    let source = Source::read_only(&runtime.base().paths().repo_root, runtime.base().env());
    let facts = match task_outcome(runtime, &source, attempt, false) {
        Ok(ActionOutcome::Evidence(facts)) => facts,
        Ok(_) => return Ok(None),
        Err(error) => {
            tracing::warn!(batch = attempt.batch.id, %error, "cannot verify coverage evidence");
            return Ok(None);
        }
    };
    match evidence::validate(attempt, &facts, now) {
        Ok(receipt) => Ok(Some(receipt.evidence)),
        Err(error) => {
            tracing::info!(batch = attempt.batch.id, %error, "coverage evidence not accepted");
            Ok(None)
        }
    }
}

/// A claim can survive the mint but miss the action-id checkpoint. Resolve
/// its permanent key without replaying creation against a changed definition.
pub(crate) fn action_id(
    runtime: &Stored,
    attempt: &BatchAttempt,
) -> Result<Option<String>, OrbitError> {
    if let Some(id) = &attempt.action_id {
        return Ok(Some(id.clone()));
    }
    Ok(runtime
        .stores()
        .tasks()
        .automation_task_for_key(&attempt.action_key)?
        .map(|task| task.id))
}

pub(crate) fn job_outcome(
    runtime: &Run,
    source: &Source<'_>,
    attempt: &BatchAttempt,
) -> Result<ActionOutcome, AutomationError> {
    let Some(id) = attempt.action_id.as_deref() else {
        return Ok(ActionOutcome::Pending);
    };

    let run = match show_job_run(runtime, id) {
        Ok(run) => run,
        Err(OrbitError::NotFound {
            kind: NotFoundKind::JobRun,
            ..
        }) => {
            return Ok(ActionOutcome::Failed {
                retryable: true,
                reason: "job_run_deleted_without_accepted_evidence".into(),
            });
        }
        Err(error) => return Err(error.into()),
    };
    let stopped = run.state.is_terminal() && run_owner_liveness(&run) == RunOwnerLiveness::Stopped;

    // Only a canonical persisted step result can attest job-only examination.
    let input = run.input.as_ref();
    let expected =
        serde_json::to_value(attempt).map_err(|e| AutomationError::Evidence(e.to_string()))?;

    if ["batch", "input_digest", "attempt", "action_key"]
        .iter()
        .any(|key| {
            input
                .and_then(|input| input.get("automation"))
                .and_then(|automation| automation.get(key))
                != expected.get(key)
        })
    {
        return Err(AutomationError::Deferred(DeferredReason::JobInputMismatch));
    }

    // The most recent step carrying evidence wins.
    for step in run.steps.iter().rev() {
        if let Some(value) = step
            .agent_response_json
            .as_ref()
            .and_then(|response| response.get("coverage_evidence"))
        {
            let bytes =
                serde_json::to_vec(value).map_err(|e| AutomationError::Evidence(e.to_string()))?;
            let verified = source_verified(source, &attempt.batch)?;
            return Ok(ActionOutcome::Evidence(EvidenceFacts {
                artifact_digest: digest(&bytes),
                bytes,
                reference: format!("run:{id}/step:{}", step.step_index),
                submitted_by: format!("run:{id}"),
                authorized: true,
                source_verified: verified,
                action_stopped: stopped,
                changed_paths: changed_paths(source, &attempt.batch, verified)?,
            }));
        }
    }

    if stopped {
        return Ok(ActionOutcome::Failed {
            // Only ordinary failures automatically retry. Held needs operator
            // attention; Timeout, like cancellation, requires explicit recovery.
            retryable: run.state == JobRunState::Failed,
            reason: "job_stopped_without_accepted_evidence".into(),
        });
    }

    Ok(ActionOutcome::Pending)
}

/// `Ok(false)` is a frozen-batch mismatch. Fetch, deadline, budget, and
/// spawn failures stay deferred so a closed action is not settled as
/// unverifiable coverage and a retry is not spent.
fn source_verified(source: &Source<'_>, batch: &CoverageBatch) -> Result<bool, AutomationError> {
    match source.verify_batch(batch) {
        Ok(()) => Ok(true),
        Err(error) if is_batch_mismatch(&error) => Ok(false),
        Err(error) => Err(error),
    }
}

/// The frozen deliveries' changed paths. An unverified source settles as
/// `source_unverifiable` first, so it is not read.
fn changed_paths(
    source: &Source<'_>,
    batch: &CoverageBatch,
    verified: bool,
) -> Result<BTreeMap<String, Vec<String>>, AutomationError> {
    if !verified {
        return Ok(BTreeMap::new());
    }
    source.delivery_changed_paths(batch)
}

/// [ORB-15186] The review's agent persisted no execution summary: the task
/// has none, or the one it carries is still the text Orbit derived. The
/// derived-summary history event is not consulted: it survives an agent's
/// later replacement, so the current text decides [ORB-15255].
fn agent_summary_missing(task: &Task) -> bool {
    let summary = task.execution_summary.trim();
    summary.is_empty() || summary.starts_with(DERIVED_EXECUTION_SUMMARY_PREFIX)
}

/// Who submitted the coverage bytes with `artifact_digest`, as the
/// Store-authored witness proves, or `None` when the witness does not bind
/// those bytes to this task's assigned run.
fn evidence_owner(
    runtime: &Run,
    task: &Task,
    artifact_digest: &str,
) -> Result<Option<String>, AutomationError> {
    let Some(artifact) =
        task::get_task_artifact(runtime.stored(), &task.id, EVIDENCE_AUTHORITY_ARTIFACT)?
    else {
        return Ok(None);
    };
    let Ok(submission) = serde_json::from_slice::<EvidenceSubmission>(&artifact.content) else {
        return Ok(None);
    };

    // The submission has to name this task, this artifact and this task's run.
    if submission.action_id != task.id
        || submission.evidence_digest != artifact_digest
        || task.job_run_id.as_deref() != Some(&submission.run_id)
    {
        return Ok(None);
    }
    if let Some(claimed) = &submission.claim {
        return claimed_owner(runtime.stored(), task, &submission.run_id, claimed);
    }

    // A follower's run is not in this store; only a claimed witness proves it.
    if !runtime.stored().task_run_is_local(task) {
        return Ok(None);
    }
    let run = match show_job_run(runtime, &submission.run_id) {
        Ok(run) => run,
        Err(OrbitError::NotFound {
            kind: NotFoundKind::JobRun,
            ..
        }) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    // Exact, untrimmed membership. A padded stored id must not match the
    // canonical task: that would flip `assigned` and the `run:<id>` owner.
    // The singular key still counts; the array half is the shared raw reader.
    let assigned = run.input.as_ref().is_some_and(|input| {
        input.get("task_id").and_then(serde_json::Value::as_str) == Some(task.id.as_str())
            || recorded_task_ids(input).iter().any(|id| *id == task.id)
    });

    Ok(assigned.then(|| format!("run:{}", submission.run_id)))
}

/// [ORB-15962] A claimed worker's coverage, verified against the owner's
/// durable claim journal rather than the follower's run record or a live
/// claim: a landed claim is legitimately settled, and the mutation receipts
/// pruned after settlement are not consulted. The witness must name a claim
/// admitted for this task to the follower machine the task's run is linked
/// to, bound to exactly that run.
fn claimed_owner(
    runtime: &Stored,
    task: &Task,
    run_id: &str,
    claimed: &ClaimedSubmission,
) -> Result<Option<String>, AutomationError> {
    if task
        .job_run_machine
        .as_ref()
        .map(|location| location.machine_id.as_str())
        != Some(claimed.machine_id.as_str())
    {
        return Ok(None);
    }
    let Some(state) = runtime
        .stores()
        .tasks()
        .execution_claim_state(&claimed.claim_id)?
    else {
        return Ok(None);
    };
    let bound = state
        .bound_run
        .as_ref()
        .is_some_and(|run| run.machine_id == claimed.machine_id && run.run_id == run_id);
    let admitted =
        state.claim.task_id == task.id && state.claim.executed_on.machine_id == claimed.machine_id;
    Ok((bound && admitted).then(|| format!("run:{}/{run_id}", claimed.machine_id)))
}

/// The open (`Claimed` or `Admitted`) delivery batch attempt `task_id` owes
/// in this workspace's automation consumers, if any. When a `Claimed` attempt
/// has not yet checkpointed its `action_id`, the returned copy carries
/// `task_id` once resolved through its durable action key.
pub(crate) fn open_delivery_batch_attempt(
    runtime: &Stored,
    task_id: &str,
) -> Result<Option<BatchAttempt>, OrbitError> {
    let Some(machine) = runtime.automation_machine_identity() else {
        return Ok(None);
    };
    let prefix = format!("{machine}/{}/", runtime.base().workspace_id()?);
    let store = runtime.sqlite_store()?;
    let found = for_each_workspace_consumer_state(
        &prefix,
        |after, limit| {
            store
                .read()
                .and_then(|snapshot| snapshot.automation().states_page(&prefix, after, limit))
        },
        |state| &state.consumer,
        |state| {
            let Some(attempt) = state.active.as_ref().filter(|attempt| {
                matches!(attempt.state, BatchState::Claimed | BatchState::Admitted)
            }) else {
                return Ok(ControlFlow::Continue(()));
            };
            let matches = attempt.action_id.as_deref() == Some(task_id)
                || (attempt.action_id.is_none()
                    && action_id(runtime, attempt)?.as_deref() == Some(task_id));
            if matches {
                let mut resolved = attempt.clone();
                if resolved.action_id.is_none() {
                    resolved.action_id = Some(task_id.to_string());
                }
                Ok(ControlFlow::Break(resolved))
            } else {
                Ok(ControlFlow::Continue(()))
            }
        },
    )?;
    Ok(found.break_value())
}

/// Find an earlier attempt replaced by the active retry or an accepted receipt.
pub(crate) fn superseded_delivery_attempt(
    runtime: &Stored,
    task_id: &str,
) -> Result<Option<String>, OrbitError> {
    let Some(machine) = runtime.automation_machine_identity() else {
        return Ok(None);
    };
    // The task's own key names the one batch and attempt that can be replaced.
    let Some((batch, prev)) = runtime
        .stores()
        .tasks()
        .task_action_key(task_id)?
        .as_deref()
        .and_then(parse_attempt_action_key)
        .map(|(batch, attempt)| (batch.to_string(), attempt))
    else {
        return Ok(None);
    };
    let prefix = format!("{machine}/{}/", runtime.base().workspace_id()?);
    let store = runtime.sqlite_store()?;
    let result = for_each_workspace_consumer_state(
        &prefix,
        |after, limit| {
            store
                .read()
                .and_then(|snapshot| snapshot.automation().states_page(&prefix, after, limit))
        },
        |state| &state.consumer,
        |state| {
            if let Some(active) = &state.active {
                // The current action must remain available for recovery, even if
                // an older receipt exists for the same batch.
                if active.action_id.as_deref() == Some(task_id) {
                    return Ok(ControlFlow::Continue(()));
                }
                if active.batch.id == batch && prev < active.attempt {
                    return Ok(ControlFlow::Break(format!(
                        "consumer {} batch {batch} attempt {prev} was superseded by attempt {}",
                        state.consumer, active.attempt
                    )));
                }
            }
            let receipt = store
                .read()
                .and_then(|snapshot| snapshot.automation().receipt(&state.consumer, &batch))?;
            if let Some(receipt) = receipt
                && receipt.action_id != task_id
                && precedes_action(runtime, &batch, prev, &receipt.action_id)?
            {
                return Ok(ControlFlow::Break(format!(
                    "consumer {} batch {batch} attempt {prev} was superseded by settled receipt for {}",
                    state.consumer, receipt.action_id
                )));
            }
            Ok(ControlFlow::Continue(()))
        },
    )?;
    Ok(result.break_value())
}

/// Whether `action_id` is a later attempt of `batch` than `prev`: an attempt
/// made after the one a receipt settled for was not replaced by it.
fn precedes_action(
    runtime: &Stored,
    batch: &str,
    prev: u32,
    action_id: &str,
) -> Result<bool, OrbitError> {
    Ok(runtime
        .stores()
        .tasks()
        .task_action_key(action_id)?
        .as_deref()
        .and_then(parse_attempt_action_key)
        .is_some_and(|(receipt_batch, receipt_attempt)| {
            receipt_batch == batch && prev < receipt_attempt
        }))
}

/// Whether `run_id` is the local Orbit run that owns `task` as `evidence_owner`
/// authenticates it: `task.job_run_id` names `run_id`, the run is local to this
/// store, and its recorded input names `task.id`.
pub(crate) fn is_task_own_orbit_run(
    runtime: &Run,
    task: &Task,
    run_id: Option<&str>,
) -> Result<bool, OrbitError> {
    let Some(run_id) = run_id.map(str::trim).filter(|id| !id.is_empty()) else {
        return Ok(false);
    };
    if task.job_run_id.as_deref() != Some(run_id) || !runtime.stored().task_run_is_local(task) {
        return Ok(false);
    }
    let run = match show_job_run(runtime, run_id) {
        Ok(run) => run,
        Err(OrbitError::NotFound {
            kind: NotFoundKind::JobRun,
            ..
        }) => return Ok(false),
        Err(error) => return Err(error),
    };
    Ok(run.input.as_ref().is_some_and(|input| {
        input.get("task_id").and_then(serde_json::Value::as_str) == Some(task.id.as_str())
            || recorded_task_ids(input).iter().any(|id| *id == task.id)
    }))
}
