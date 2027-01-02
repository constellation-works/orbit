use chrono::Utc;
use orbit_common::OrbitError;
use orbit_types::task::{TaskComment, TaskDecision, TaskHistoryEntry, TaskStatus};
use orbit_types::workflow::{
    BASELINE_RED_HOLD_EVENT, BaselineRedHold, CANDIDATE_HELD_EVENT, FailureHandoffDecision,
    HeldCandidate, ProviderFailureClass, UPGRADE_PENDING_ERROR_CODE, upgrade_pending_kind,
};
use serde_json::{Value, json};
use std::path::Path;

use super::PipelineFailure;
use crate::context::RuntimeHostRunSettings;
use crate::context::{
    HostEnvironment, ReviewGate, RunLifecycle, TaskAutomationUpdate, VcsEnvironment,
};
use crate::executor::automation::vcs::candidate::claim::carry_to_durable_ref;
use crate::executor::automation::vcs::candidate::commit_failure_candidate;
use crate::executor::automation::vcs::worktree::{commit_at, head_branch};

/// Required validation could not find a tool; the candidate was not judged
/// [ORB-13987].
const VALIDATION_ENVIRONMENT_EVENT: &str = "validation_environment_blocked";

/// Largest failure diagnostic the owner sign-off comment repeats; the run
/// record holds the full text.
const MAX_OWNER_SIGNOFF_DIAGNOSTIC_BYTES: usize = 16 * 1024;

/// Why a durable hold keeps a candidate out of publication.
///
/// Every hold keeps a committed candidate, pushes it to its durable ref on
/// `origin` [ORB-14905], records it in the task's history for admission to
/// offer to the task's next run on any host, and opens no PR. A refused push
/// never stops the hold. `candidate_resume` treats each decision as
/// preserving.
pub(super) enum CandidateHold<'a> {
    /// The implementer is waiting on recorded owner approval [ORB-23956].
    ///
    /// [ORB-23966] The candidate must not strand in the run's worktree.
    /// Task status is not written here: run finalization holds the run and
    /// blocks the coupled task with the declared message. Once the approval is
    /// recorded, the operator returns the task to the backlog (or
    /// `in-progress`) and a new run resumes this candidate; the held run
    /// itself is not resumed.
    OwnerSignoff,
    /// Required validation could not run because a tool was missing
    /// [ORB-13987].
    ///
    /// `orbit job resume` reruns validation on this exact head once the
    /// environment is fixed. The task is blocked under its own event, which
    /// the blocked-task recovery backstop does not treat as a code failure. An
    /// operator may return the task to the backlog instead, and a claim on
    /// another host may take it next.
    ValidationEnvironment,
    /// The provider failed the run [ORB-14266].
    ///
    /// Task status is not written here: run finalization moves it to `backlog`
    /// under a provider failure hold, for local and PR pipelines alike, and
    /// the next run resumes on a crew the hold permits. Only a refused push is
    /// recorded in a task comment: the candidate is host-local.
    ProviderFailure,
    /// An Orbit upgrade refused the agent mid-step
    /// ([`UPGRADE_PENDING_MARKER`](orbit_types::workflow::UPGRADE_PENDING_MARKER)).
    ///
    /// A newer `orbit` replaced the installed one while the step ran, and
    /// every `orbit` command its agent ran was refused. That is the host's
    /// state, not the candidate's. Task status is not written here: run
    /// finalization returns it to the backlog, and its next run, once the
    /// upgrade settles, resumes this candidate.
    UpgradePending,
    /// The parent of a blocking child stopped waiting for it
    /// ([`CHILD_TIMEOUT_ERROR_CODE`](orbit_types::workflow::CHILD_TIMEOUT_ERROR_CODE)).
    ///
    /// The parent's wait expired and it cancelled this run, so nothing judged
    /// the candidate. Task status is not written here: the cancellation
    /// returns it to the backlog naming the timeout and this candidate.
    ChildTimeout {
        /// The cancel stopped a review. Its reviewer's edits are the
        /// cancellation's own repair commit, so the candidate is the reviewed
        /// head and nothing else is committed.
        review_stopped: bool,
    },
    /// The required command fails on the base exactly as on the candidate
    /// [ORB-14258].
    ///
    /// The task goes back to `backlog` under a [`BASELINE_RED_HOLD_EVENT`]
    /// whose note carries the hold, so admission withholds it until the base
    /// ref moves to a commit where the command may pass.
    ///
    /// The hold comment is one line that names the run; it does not repeat
    /// where the candidate is. Read that from the structured evidence instead.
    /// The output's `carry` is `durable` with `durable_ref` naming the ref, or
    /// `failed` with `carry_failure` holding the push diagnostic and no ref,
    /// which leaves the candidate on this host. The `candidate_held` history
    /// entry's typed `CandidateHeld` decision carries the same `durable_ref`
    /// and `carry_failure`.
    BaselineRed(&'a BaselineRedHold),
}

/// What one [`CandidateHold`] adds to the shared hold.
struct HoldRecord {
    decision: FailureHandoffDecision,
    /// The task's status change; empty when another owner writes the status.
    transition: TaskAutomationUpdate,
    comment: Option<String>,
    /// Output fields beside the ones every hold records.
    fields: Value,
}

/// Read the branch and committed head kept by a failure handoff.
pub(super) fn candidate_head(
    process_env: &dyn VcsEnvironment,
    workspace_path: &Path,
) -> Result<(String, String), OrbitError> {
    let branch = head_branch(process_env, workspace_path)?;
    let head_sha = commit_at(process_env, workspace_path, "HEAD")?;
    Ok((branch, head_sha))
}

/// Bound a quoted failure diagnostic without splitting a UTF-8 character.
fn bounded_diagnostic(error_message: &str) -> String {
    let diagnostic = error_message.trim();
    let cut =
        orbit_common::text::floor_char_boundary(diagnostic, MAX_OWNER_SIGNOFF_DIAGNOSTIC_BYTES);
    let mut bounded = diagnostic[..cut].to_string();
    if cut < diagnostic.len() {
        bounded.push_str(&format!(
            "\n[truncated to {cut} of {} bytes]",
            diagnostic.len()
        ));
    }
    bounded
}

/// The spec digest a later run compares before resuming this candidate
/// [ORB-13985], read after this handoff's own selector widening.
pub(super) fn recorded_spec_digest<H: RunLifecycle + ?Sized>(
    host: &H,
    task_id: &str,
) -> Result<String, OrbitError> {
    Ok(host.get_task(task_id)?.spec_digest())
}

/// [ORB-14905] Push a held, committed candidate to its durable ref on
/// `origin` — the ref a failed claimed leaf carries its candidate to
/// [ORB-14338] — and describe where it is. Under a distributed drain the
/// task's next run may be a claim on another host, which can fetch the
/// candidate only from `origin`. A refused push never stops the hold: the
/// candidate stays on this host, and the record says why.
fn carry_held_candidate<H: RunLifecycle + ReviewGate + HostEnvironment + ?Sized>(
    host: &H,
    task: &orbit_types::task::Task,
    failure: PipelineFailure<'_>,
    branch: &str,
    head_sha: &str,
    workspace_path: &Path,
) -> Result<HeldCandidate, OrbitError> {
    let PipelineFailure {
        run_id,
        failed_step_id,
        ..
    } = failure;
    let carried = carry_to_durable_ref(host, workspace_path, branch, head_sha, &task.id, run_id);
    if let Err(reason) = &carried {
        tracing::warn!(
            run_id,
            task_id = %task.id,
            head_sha,
            error = %reason,
            "held candidate could not be pushed to a durable ref; it stays on this host"
        );
    }
    Ok(HeldCandidate {
        run_id: run_id.to_string(),
        machine_id: host.local_machine_id(),
        branch: branch.to_string(),
        head_sha: head_sha.to_string(),
        failed_step_id: failed_step_id.to_string(),
        durable_ref: carried.as_ref().ok().cloned(),
        carry_failure: carried.err(),
        task_spec_digest: recorded_spec_digest(host, &task.id)?,
    })
}

/// The history entry admission reads to offer `held` to the task's next
/// claim, on whichever host.
fn held_history(held: &HeldCandidate) -> TaskHistoryEntry {
    TaskHistoryEntry::new(Utc::now(), "system", CANDIDATE_HELD_EVENT)
        .with_note(Some(held.text()))
        .with_decision(Some(TaskDecision::CandidateHeld(held.clone())))
}

/// Where `held` is, for the hold's comment: on `origin`, or only on this
/// host with the push diagnostic.
fn held_place(held: &HeldCandidate) -> String {
    match (&held.durable_ref, &held.carry_failure) {
        (Some(reference), _) => format!(
            "The candidate is on `origin` at `{reference}`, so a later run of the task can fetch \
             it on any host."
        ),
        (None, failure) => {
            let machine = held
                .machine_id
                .as_deref()
                .map_or_else(|| "this host".to_string(), |id| format!("machine `{id}`"));
            format!(
                "The candidate is host-local: pushing it to a durable ref on `origin` failed, so \
                 it exists only on {machine}, and a run of the task on any other host implements \
                 it afresh.\n\n```text\n{}\n```",
                failure.as_deref().unwrap_or("no diagnostic")
            )
        }
    }
}

/// The hold output's record of where `held` is.
fn insert_carry(output: &mut Value, held: &HeldCandidate) {
    output["carry"] = json!(if held.durable_ref.is_some() {
        "durable"
    } else {
        "failed"
    });
    if let Some(reference) = &held.durable_ref {
        output["durable_ref"] = json!(reference);
    }
    if let Some(failure) = &held.carry_failure {
        output["carry_failure"] = json!(failure);
    }
}

/// Keep a worktree whose implementer [ORB-14269] or step recovery
/// [ORB-14268] declared a blocker.
///
/// Unlike a validation-environment failure, the tree may still be dirty:
/// nothing is committed, pushed, or published. The task is blocked under
/// [`TASK_BLOCKED_BY_AGENT_EVENT`](orbit_types::workflow::TASK_BLOCKED_BY_AGENT_EVENT)
/// with the kind in the note. Resume does not undo that block.
///
/// [ORB-14905] Unlike the holds below it publishes no durable candidate ref:
/// it commits nothing, so there is no candidate commit to push, and
/// `candidate_resume` never resumes its decision.
pub(super) fn preserve_agent_blocked_candidate<
    H: RunLifecycle + RuntimeHostRunSettings + ?Sized,
>(
    host: &H,
    task: &orbit_types::task::Task,
    failure: PipelineFailure<'_>,
    workspace_path: &Path,
) -> Result<Value, OrbitError> {
    let PipelineFailure {
        run_id,
        failed_step_id,
        error_message,
        ..
    } = failure;
    let (branch, head_sha) =
        candidate_head(&host.run_settings().execution.delivery, workspace_path)?;
    // The step failure carries the blocker as text; parse it once here and
    // record it typed beside the note, which keeps its kind for older readers.
    let blocker = orbit_types::workflow::AgentBlocker::from_step_failure_message(error_message)
        .map(|mut blocker| {
            // Redacted like the status note beside it.
            blocker.evidence = orbit_common::security::redaction::redact_all(&blocker.evidence);
            blocker
        });
    let kind = blocker
        .as_ref()
        .map_or("unspecified", |blocker| blocker.kind.as_str())
        .to_string();
    let note = format!(
        "{} kind={kind} an agent declared a blocker: run={run_id}, \
         failed_step={failed_step_id}, candidate={head_sha}, branch={branch}; no PR was opened",
        orbit_types::workflow::TASK_BLOCKED_BY_AGENT_MARKER
    );
    host.apply_task_automation_update(
        &task.id,
        TaskAutomationUpdate {
            status: Some(TaskStatus::Blocked),
            status_event: Some(orbit_types::workflow::TASK_BLOCKED_BY_AGENT_EVENT.to_string()),
            status_note: Some(note.clone()),
            status_decision: blocker
                .map(|blocker| orbit_types::task::TaskDecision::AgentBlocked { blocker }),
            append_comments: vec![TaskComment {
                actor: None,
                at: Utc::now(),
                by: "system".to_string(),
                message: format!(
                    "Delivery stopped because an agent reported a blocker; inspect \
                     `orbit run show {run_id} --json` to resolve it and preserve the candidate."
                ),
                operation_id: None,
            }],
            ..TaskAutomationUpdate::default()
        },
    )?;

    Ok(json!({
        "phase": "failure_handoff",
        "decision": FailureHandoffDecision::BlockedByAgent.as_str(),
        "task_id": task.id,
        "handoff_run_id": run_id,
        "failed_step_id": failed_step_id,
        "branch": branch,
        "head_sha": head_sha,
        "blocker_kind": kind,
        "worktree": workspace_path,
        "recovery": format!(
            "Leave the worktree in place. Inspect its changes, stage only the intended paths with `git -C {worktree} add -A -- <paths>`, then save them with `git -C {worktree} diff --cached --binary HEAD > .orbit/tmp/{task_id}-salvage.patch`. Attach the patch with `orbit task artifact put {task_id} .orbit/tmp/{task_id}-salvage.patch` and name it in a task comment. Once the blocker is resolved and the run has stopped, requeue with `orbit task requeue {task_id} --discard-candidate --reason '<why it can continue>'`; the next run starts fresh.",
            worktree = workspace_path.display(),
            task_id = task.id,
        ),
        "candidate_preserved": true,
        "pr_created": false,
        "task_status": "blocked",
        "task_spec_digest": recorded_spec_digest(host, &task.id)?,
    }))
}

/// Keep a candidate the failure did not judge: commit it when the run may
/// have left uncommitted work, carry it to its durable ref, and record the
/// hold on the task. Nothing is published to the branch and no PR is opened.
pub(super) fn hold_candidate<H: RunLifecycle + ReviewGate + HostEnvironment + ?Sized>(
    host: &H,
    task: &orbit_types::task::Task,
    failure: PipelineFailure<'_>,
    hold: CandidateHold<'_>,
    workspace_path: &Path,
) -> Result<Value, OrbitError> {
    let head_only = || candidate_head(&host.run_settings().execution.delivery, workspace_path);
    let (branch, head_sha, committed_files) = match hold {
        // Validation only runs on a clean, committed candidate, so there is
        // nothing to commit.
        CandidateHold::ValidationEnvironment | CandidateHold::BaselineRed(_) => {
            let (branch, head_sha) = head_only()?;
            (branch, head_sha, None)
        }
        CandidateHold::ChildTimeout {
            review_stopped: true,
        } => {
            let (branch, head_sha) = head_only()?;
            (branch, head_sha, Some(Vec::new()))
        }
        CandidateHold::OwnerSignoff
        | CandidateHold::ProviderFailure
        | CandidateHold::UpgradePending
        | CandidateHold::ChildTimeout {
            review_stopped: false,
        } => {
            let (head_sha, committed_files) =
                commit_failure_candidate(host, failure.run_id, workspace_path, task)?;
            let branch = head_branch(&host.run_settings().execution.delivery, workspace_path)?;
            (branch, head_sha, Some(committed_files))
        }
    };
    let held = carry_held_candidate(host, task, failure, &branch, &head_sha, workspace_path)?;
    let HoldRecord {
        decision,
        transition,
        comment,
        fields,
    } = match hold {
        CandidateHold::OwnerSignoff => owner_signoff_record(failure, &held),
        CandidateHold::ValidationEnvironment => validation_environment_record(&held),
        CandidateHold::ProviderFailure => provider_failure_record(failure, &held),
        CandidateHold::UpgradePending => upgrade_pending_record(failure, &held),
        CandidateHold::ChildTimeout { .. } => child_timeout_record(failure, &held),
        CandidateHold::BaselineRed(hold) => baseline_red_record(task, hold, &held),
    };
    host.apply_task_automation_update(
        &task.id,
        TaskAutomationUpdate {
            append_comments: comment
                .into_iter()
                .map(|message| TaskComment {
                    actor: None,
                    at: Utc::now(),
                    by: "system".to_string(),
                    message,
                    operation_id: None,
                })
                .collect(),
            append_history: vec![held_history(&held)],
            ..transition
        },
    )?;

    let mut output = fields;
    output["phase"] = json!("failure_handoff");
    output["decision"] = json!(decision.as_str());
    output["task_id"] = json!(task.id);
    output["handoff_run_id"] = json!(held.run_id);
    output["failed_step_id"] = json!(held.failed_step_id);
    output["branch"] = json!(held.branch);
    output["head_sha"] = json!(held.head_sha);
    output["candidate_preserved"] = json!(true);
    output["pr_created"] = json!(false);
    output["task_spec_digest"] = json!(held.task_spec_digest);
    if let Some(committed_files) = committed_files {
        output["committed_files"] = json!(committed_files);
    }
    insert_carry(&mut output, &held);
    Ok(output)
}

fn owner_signoff_record(failure: PipelineFailure<'_>, held: &HeldCandidate) -> HoldRecord {
    let HeldCandidate {
        run_id,
        branch,
        head_sha,
        failed_step_id,
        ..
    } = held;
    let diagnostic = bounded_diagnostic(failure.error_message);
    HoldRecord {
        decision: FailureHandoffDecision::HeldOwnerSignoff,
        transition: TaskAutomationUpdate::default(),
        comment: Some(format!(
            "## Owner sign-off\n\nRun `{run_id}` stopped at `{failed_step_id}`: the \
             implementer declared `owner_signoff_required` because recorded owner \
             approval is still missing. Nothing was judged or published, and no PR \
             was opened. The candidate `{head_sha}` is committed on branch \
             `{branch}`. Its location below says whether another host can fetch it.\n\n{}\n\nOnce the \
             approval is recorded on the task, move the task back to `backlog` (or \
             `in-progress`) and start a new delivery run. If the candidate is host-local, \
             recover or push the named head before routing that run to another host. Do \
             not resume the held run (`orbit job resume` refuses held runs of this \
             kind).\n\n## Failure\n\n```text\n{diagnostic}\n```",
            held_place(held)
        )),
        fields: json!({}),
    }
}

fn validation_environment_record(held: &HeldCandidate) -> HoldRecord {
    let HeldCandidate {
        run_id,
        branch,
        head_sha,
        failed_step_id,
        ..
    } = held;
    HoldRecord {
        decision: FailureHandoffDecision::BlockedValidationEnvironment,
        transition: TaskAutomationUpdate {
            status: Some(TaskStatus::Blocked),
            status_event: Some(VALIDATION_ENVIRONMENT_EVENT.to_string()),
            status_note: Some(format!(
                "required validation lacked a tool in its environment: run={run_id}, \
                 failed_step={failed_step_id}, candidate={head_sha}, branch={branch}; the \
                 candidate was not judged and no PR was opened"
            )),
            status_decision: Some(TaskDecision::RunTransition {
                run_id: run_id.clone(),
                failure: None,
            }),
            ..TaskAutomationUpdate::default()
        },
        comment: Some(format!(
            "Validation failed because a required tool is missing; inspect \
             `orbit run show {run_id} --json` to restore it and resume."
        )),
        fields: json!({"task_status": "blocked"}),
    }
}

fn provider_failure_record(failure: PipelineFailure<'_>, held: &HeldCandidate) -> HoldRecord {
    let HeldCandidate {
        run_id,
        branch,
        head_sha,
        failed_step_id,
        ..
    } = held;
    let class = ProviderFailureClass::of(None, Some(failure.error_message))
        .map_or("provider_failure", |class| class.as_str());
    HoldRecord {
        decision: FailureHandoffDecision::HeldProviderFailure,
        transition: TaskAutomationUpdate::default(),
        comment: held.carry_failure.is_some().then(|| {
            format!(
                "## Provider failure\n\nRun `{run_id}` failed at `{failed_step_id}` \
                 because of its provider ({class}). Its candidate `{head_sha}` is \
                 committed on branch `{branch}`.\n\n{}",
                held_place(held)
            )
        }),
        fields: json!({"provider_failure": class}),
    }
}

fn upgrade_pending_record(failure: PipelineFailure<'_>, held: &HeldCandidate) -> HoldRecord {
    let HeldCandidate {
        run_id,
        branch,
        head_sha,
        failed_step_id,
        ..
    } = held;
    let kind = upgrade_pending_kind(failure.error_message).unwrap_or(UPGRADE_PENDING_ERROR_CODE);
    HoldRecord {
        decision: FailureHandoffDecision::HeldUpgradePending,
        transition: TaskAutomationUpdate::default(),
        comment: Some(format!(
            "## Orbit upgrade\n\nRun `{run_id}` stopped at `{failed_step_id}`: an Orbit \
             upgrade refused its agent's `orbit` commands (kind `{kind}`). This is the \
             host's upgrade, not the candidate, so no repair or review budget was spent \
             and nothing was published. The candidate `{head_sha}` is committed on branch \
             `{branch}`, and the task's next run resumes it once the upgrade \
             settles.\n\n{}",
            held_place(held)
        )),
        fields: json!({"blocker_kind": kind}),
    }
}

fn child_timeout_record(failure: PipelineFailure<'_>, held: &HeldCandidate) -> HoldRecord {
    let HeldCandidate {
        run_id,
        branch,
        head_sha,
        failed_step_id,
        ..
    } = held;
    HoldRecord {
        decision: FailureHandoffDecision::HeldChildTimeout,
        transition: TaskAutomationUpdate::default(),
        comment: Some(format!(
            "## Wait timeout\n\nRun `{run_id}` was cancelled at `{failed_step_id}`: \
             {}. Nothing judged the candidate, so no repair or review budget was spent \
             and nothing was published. The candidate `{head_sha}` is committed on \
             branch `{branch}`, and the task's next run resumes it.\n\n{}",
            failure.error_message.trim(),
            held_place(held)
        )),
        fields: json!({}),
    }
}

fn baseline_red_record(
    task: &orbit_types::task::Task,
    hold: &BaselineRedHold,
    held: &HeldCandidate,
) -> HoldRecord {
    let HeldCandidate {
        run_id,
        branch,
        head_sha,
        failed_step_id,
        ..
    } = held;
    let base_ref = if hold.base_ref.is_empty() {
        "the base".to_string()
    } else {
        format!("`{}`", hold.base_ref)
    };
    let publication = task.github_pr_number().map_or_else(
        || "no PR was opened".to_string(),
        |number| {
            format!(
                "existing PR #{number} remains on its previously published head; this failing \
                 candidate was not pushed to its branch"
            )
        },
    );
    let note = hold.text(&format!(
        "required validation `{}` is red on base {}: run={run_id}, failed_step={failed_step_id}, \
         candidate={head_sha}, branch={branch}; held in the backlog until {base_ref} moves to a \
         base where it passes{}; {publication}",
        hold.command,
        hold.base_sha,
        hold.failures_clause()
    ));
    HoldRecord {
        decision: FailureHandoffDecision::HeldBaselineRed,
        transition: TaskAutomationUpdate {
            status: Some(TaskStatus::Backlog),
            status_event: Some(BASELINE_RED_HOLD_EVENT.to_string()),
            status_note: Some(note),
            status_decision: Some(TaskDecision::BaselineRedHold(hold.clone())),
            ..TaskAutomationUpdate::default()
        },
        comment: Some(format!(
            "Validation failed because the base has the same failure; inspect \
             `orbit run show {run_id} --json` and fix the base before retrying."
        )),
        fields: json!({
            "base_ref": hold.base_ref,
            "base_sha": hold.base_sha,
            "command": hold.command,
            "task_status": "backlog",
        }),
    }
}
