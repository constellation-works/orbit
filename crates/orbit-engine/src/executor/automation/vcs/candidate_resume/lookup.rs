use orbit_common::OrbitError;
use orbit_common::text::floor_char_boundary;
use orbit_store::contract::{CandidateFreshReason, KeptClaimCandidate};
use orbit_types::task::{CANDIDATE_DISCARDED_EVENT, Task, TaskHistoryEntry, TaskStatus};
use orbit_types::workflow::{
    FailureHandoffDecision, REVIEW_EVIDENCE_FINDINGS_ARTIFACT, REVIEW_EVIDENCE_FINDINGS_EVENT,
    REVIEW_EVIDENCE_HOLD_ARTIFACT, REVIEW_EVIDENCE_RECEIVED_EVENT, ReviewEvidenceFindings,
    ReviewEvidenceHold, ReviewGateHistoryNote, is_claimed_run,
};
use serde_json::{Value, json};
use std::path::Path;

use super::adopt::{Adoption, adopt_published_branch};
use super::apply::{Applied, apply, outcome_name, output, record, record_for_task, resume, tail};
use super::pending::{self, PendingClaimedResumeIdentity, PendingClaimedResumeKind};
use super::{
    Candidate, ClaimSource, ForeignRun, Fresh, MAX_REPAIR_OUTPUT_BYTES, Outcome, Preserved,
    REVIEW_VERDICT_STEP,
};
use crate::context::{HostEnvironment, ReviewGate, RunLifecycle};
use crate::executor::automation::input::{
    canonicalize_existing_dir, input_string_field, required_input_string, required_job_run_id,
};
use crate::executor::automation::vcs::operations::valid_candidate_ref;

/// How the task's latest status decision released held run `run_id`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HeldDecision {
    /// Every named check arrived: review the held candidate again.
    Received,
    /// [ORB-18660] An owner evidence run reported findings: repair it.
    Findings,
}

/// Apply the task's preserved candidate onto this run's base, if it may be
/// resumed, and decide whether the implementation step runs.
pub(in crate::executor::automation) fn candidate_resume<
    H: RunLifecycle + ReviewGate + HostEnvironment + ?Sized,
>(
    host: &H,
    input: &Value,
) -> Result<Value, OrbitError> {
    let run_id = required_job_run_id(input, "candidate_resume")?.to_string();
    let workspace_path = canonicalize_existing_dir(
        required_input_string(input, "workspace_path")?,
        "workspace_path",
    )?;
    let base_sha = required_input_string(input, "base_sha")?.to_string();
    let task_ids = input
        .get("task_ids")
        .and_then(Value::as_array)
        .map(|ids| ids.iter().filter_map(Value::as_str).collect::<Vec<_>>())
        .unwrap_or_default();
    let [task_id] = task_ids.as_slice() else {
        return Ok(output(
            &Outcome::Fresh(Fresh::new(
                "bundle",
                "a bundle run implements every task fresh",
            )),
            None,
            &base_sha,
        ));
    };
    if is_claimed_run(input) {
        if let Some(repair) = input
            .get("claim_repair")
            .filter(|repair| repair.is_object())
        {
            return claim_repair_resume(host, &run_id, task_id, repair, &workspace_path, &base_sha);
        }
        return claimed_resume(host, input, &run_id, task_id, &workspace_path, &base_sha);
    }
    let task = host.get_task(task_id)?;
    if host.source_repair_admission(&run_id)?.is_some() {
        let run = host
            .get_job_run(&run_id)?
            .ok_or_else(|| OrbitError::Execution("source repair run disappeared".into()))?;
        let request = run
            .input
            .as_ref()
            .and_then(|input| input.get(orbit_types::workflow::SOURCE_REPAIR_KEY))
            .ok_or_else(|| OrbitError::Execution("source repair admission disappeared".into()))?;
        return super::source_repair::continue_source(
            host,
            &run,
            &task,
            request,
            &workspace_path,
            &base_sha,
        );
    }
    if input.get("prior_foreign_run").is_none_or(Value::is_null)
        && let Some(binding) = host.owner_published_candidate(
            &task.id,
            input.get("prior_job_run_id").and_then(Value::as_str),
        )?
    {
        return super::source_repair::continue_published_owner(
            host,
            &run_id,
            &task,
            &binding,
            &workspace_path,
            &base_sha,
        );
    }
    let foreign = input.get("prior_foreign_run").and_then(|run| {
        Some(ForeignRun {
            run_id: input_string_field(run, "run_id")?,
            machine_id: input_string_field(run, "machine_id")?,
        })
    });
    let preserved = match &foreign {
        Some(foreign) => foreign_candidate(host, &task, foreign)?,
        None => {
            let prior_run_id = input_string_field(input, "prior_job_run_id");
            preserved_candidate(host, &task, prior_run_id)?
        }
    };
    // A claim candidate whose leaf's evidence hold was the task's latest
    // decision until its evidence arrived is the held candidate itself; until
    // the owner's evidence run reported findings on it, it is the held
    // candidate to repair [ORB-18660].
    let preserved = match preserved {
        Preserved::Usable(mut candidate) if candidate.claim.is_some() => {
            if let Some(source_run_id) = candidate.run_id.clone() {
                match held_decision(&host.get_task_history(&task.id)?, &source_run_id) {
                    Some(HeldDecision::Received) => {
                        candidate.held = true;
                        candidate.needs_review_repair = false;
                    }
                    Some(HeldDecision::Findings) => {
                        candidate.evidence_findings =
                            Some(evidence_findings(host, &task, &source_run_id)?);
                        candidate.needs_review_repair = false;
                    }
                    None => {}
                }
            }
            Preserved::Usable(candidate)
        }
        preserved => preserved,
    };
    let (candidate, outcome) = match preserved {
        Preserved::None(reason) => return Ok(output(&Outcome::Fresh(reason), None, &base_sha)),
        Preserved::Refused(candidate, reason) => (candidate, Outcome::Fresh(reason)),
        Preserved::Usable(candidate) => {
            let from_claim = candidate.claim.is_some();
            let outcome = resume(
                &host.run_settings().execution.delivery,
                &task.id,
                &candidate,
                &workspace_path,
                &base_sha,
                from_claim,
            )?;
            (candidate, outcome)
        }
    };
    record(host, &task, &run_id, &candidate, &outcome)?;
    let mut resumed = output(&outcome, Some(&candidate), &base_sha);
    // [ORB-15570] The claim's leaf opened a pull request for the candidate
    // the owner kept: this run publishes on its own branch, so its `pr_open`
    // closes that one once its own is open.
    if let Some(pull_request) = &candidate.pull_request {
        resumed["prior_pull_request"] = json!(pull_request);
        resumed["prior_pull_request_head"] = json!(candidate.prior_pull_request_head());
    }
    Ok(resumed)
}

/// [ORB-14257] Resume the candidate the owner kept from the task's last
/// claim. A bound claimed leaf records the proven resume outcome on the
/// owner's task history through the host-only worker update channel; an
/// unbound invocation (such as a standalone unit harness) writes nothing.
fn claimed_resume<H: RunLifecycle + ReviewGate + HostEnvironment + ?Sized>(
    host: &H,
    input: &Value,
    run_id: &str,
    task_id: &str,
    workspace_path: &Path,
    base_sha: &str,
) -> Result<Value, OrbitError> {
    let bound_claim = validate_worker_claim(host, task_id, run_id)?;
    let process_env = &host.run_settings().execution.delivery;
    let Some(candidate) = input
        .get("candidate")
        .and_then(|preserved| claim_candidate(preserved, None))
    else {
        return Ok(output(
            &Outcome::Fresh(Fresh::new(
                "no_candidate",
                "the claim carries no preserved candidate",
            )),
            None,
            base_sha,
        ));
    };
    let pending_identity = bound_claim.then(|| {
        PendingClaimedResumeIdentity::for_candidate(
            PendingClaimedResumeKind::KeptCandidate,
            run_id,
            task_id,
            base_sha,
            &candidate,
        )
    });
    // The claim does not carry the earlier implementer's deferral record.
    // Run the implementer again so validation cannot silently omit it.
    let outcome = match pending_identity
        .as_ref()
        .map(|identity| pending::load_verified(process_env, workspace_path, identity))
        .transpose()?
        .flatten()
    {
        Some(outcome) => outcome,
        None => {
            let outcome = resume(
                process_env,
                task_id,
                &candidate,
                workspace_path,
                base_sha,
                true,
            )?;
            if let Some(identity) = pending_identity {
                pending::save(process_env, workspace_path, identity, &outcome)?;
            }
            outcome
        }
    };
    if bound_claim {
        record_for_task(host, task_id, run_id, &candidate, &outcome)?;
    }
    let mut resumed = output(&outcome, Some(&candidate), base_sha);
    let Some(pull_request) = &candidate.pull_request else {
        if bound_claim {
            pending::clear(process_env, workspace_path);
        }
        log_claimed_resume(task_id, &outcome, &candidate);
        return Ok(resumed);
    };
    // [ORB-15308] The earlier claim opened a pull request for this
    // candidate. Continue on its branch so this leaf's push and `pr_open`
    // land on that pull request; otherwise `pr_open` closes it once this
    // leaf's own is open.
    resumed["prior_pull_request"] = json!(pull_request);
    resumed["prior_pull_request_head"] = json!(candidate.prior_pull_request_head());
    let adoption = match &outcome {
        Outcome::Fresh(_) => Adoption::Refused("the candidate was not resumed".to_string()),
        // [ORB-16890] The owner's landing stopped that pull request on a
        // check the candidate fails, and may have updated its branch since:
        // the repair publishes its own, whose `pr_open` closes it.
        _ if candidate.landing_stop.is_some() => Adoption::Refused(format!(
            "the owner's landing stopped pull request #{pull_request}; the repair opens its own"
        )),
        _ if !candidate.published => Adoption::Refused(format!(
            "branch '{}' was not pushed at {}",
            candidate.branch, candidate.head_sha
        )),
        // [ORB-15570] A held candidate kept from its evidence branch: its
        // pull request is on the leaf's own branch, without the held head.
        _ if candidate.prior_pull_request_head() != candidate.branch => Adoption::Refused(format!(
            "pull request #{pull_request} is on '{}', not the candidate's branch '{}'",
            candidate.prior_pull_request_head(),
            candidate.branch
        )),
        _ => adopt_published_branch(
            process_env,
            workspace_path,
            task_id,
            &candidate,
            &candidate.head_sha,
        )?,
    };
    match adoption {
        Adoption::Adopted => {
            resumed["reused_branch"] = json!(candidate.branch);
            resumed["reused_head_sha"] = json!(candidate.head_sha);
        }
        Adoption::Refused(reason) => {
            tracing::warn!(
                task_id,
                pull_request = %pull_request,
                branch = %candidate.branch,
                reason = %reason,
                "claimed leaf cannot continue its candidate's pull request; it will supersede it"
            );
            resumed["branch_reuse_refused"] = json!(reason);
        }
    }
    if bound_claim {
        pending::clear(process_env, workspace_path);
    }
    log_claimed_resume(task_id, &outcome, &candidate);
    Ok(resumed)
}

/// Verify that a bound worker's claim matches the `task_id` and `run_id`
/// supplied to `candidate_resume`. Returns `Ok(true)` when a matching bound
/// claim is present, `Ok(false)` for an unbound harness, and `PolicyDenied` on
/// any mismatched binding.
fn validate_worker_claim<H: RunLifecycle + ?Sized>(
    host: &H,
    task_id: &str,
    run_id: &str,
) -> Result<bool, OrbitError> {
    let Some(claim) = host.worker_claim() else {
        return Ok(false);
    };
    if claim.task_id != task_id {
        return Err(OrbitError::PolicyDenied(
            "worker task binding mismatch".into(),
        ));
    }
    if claim.run_id != run_id {
        return Err(OrbitError::PolicyDenied(
            "worker run binding mismatch".into(),
        ));
    }
    Ok(true)
}

fn log_claimed_resume(task_id: &str, outcome: &Outcome, candidate: &Candidate) {
    tracing::info!(target: "orbit_engine::executor::automation::vcs::candidate_resume",
        task_id,
        outcome = outcome_name(outcome),
        source_run_id = candidate.run_id.as_deref().unwrap_or("unknown"),
        "claimed candidate resume"
    );
}

/// The candidate a claim's leaf committed, from its kept reference (a
/// `ClaimCandidateRef`); `None` without a branch and head.
fn claim_candidate(preserved: &Value, claim: Option<ClaimSource>) -> Option<Candidate> {
    let branch = input_string_field(preserved, "branch")?;
    let head_sha = input_string_field(preserved, "head_sha")?;
    // A leaf that stopped after its last delivery step names none; its
    // candidate is complete.
    let failed_step_id =
        input_string_field(preserved, "failed_step_id").unwrap_or_else(|| "handoff".to_string());
    let needs_review_repair = failed_step_id == REVIEW_VERDICT_STEP;
    let source_claim_id = claim
        .as_ref()
        .map(|source| source.claim_id.clone())
        .or_else(|| input_string_field(preserved, "source_claim_id"));
    let source_machine_id = claim
        .as_ref()
        .map(|source| source.machine_id.clone())
        .or_else(|| input_string_field(preserved, "source_machine_id"));
    Some(Candidate {
        run_id: input_string_field(preserved, "source_run_id"),
        branch,
        head_sha,
        durable_ref: input_string_field(preserved, "durable_ref")
            .filter(|reference| valid_candidate_ref(reference)),
        failed_step_id,
        needs_review_repair,
        held: false,
        claim,
        source_claim_id,
        source_machine_id,
        landing_handoff_id: input_string_field(preserved, "landing_handoff_id"),
        published: preserved.get("published").and_then(Value::as_bool) == Some(true),
        pull_request: input_string_field(preserved, "pull_request"),
        pull_request_head: input_string_field(preserved, "pull_request_head"),
        // A record that does not parse leaves the candidate to resume
        // without its review's repair.
        interrupted_review: preserved
            .get("interrupted_review")
            .filter(|review| !review.is_null())
            .and_then(|review| serde_json::from_value(review.clone()).ok()),
        landing_stop: input_string_field(preserved, "landing_stop"),
        evidence_findings: None,
    })
}

/// The candidate recorded by the failure handoff of the run the task was last
/// linked to, or else the one its evidence hold kept, or why there is none to
/// resume.
fn preserved_candidate<H: RunLifecycle + ReviewGate + ?Sized>(
    host: &H,
    task: &Task,
    prior_run_id: Option<String>,
) -> Result<Preserved, OrbitError> {
    let Some(prior_run_id) = prior_run_id else {
        return Ok(Preserved::None(Fresh::new(
            "no_prior_run",
            "no earlier run is linked to the task",
        )));
    };
    let checkpoint = host
        .read_run_state(&prior_run_id)?
        .and_then(|state| state.failure_activity_checkpoint);
    let Some(checkpoint) = checkpoint.filter(|checkpoint| {
        checkpoint.activity_name == "pr_failure_handoff"
            && FailureHandoffDecision::from_output(&checkpoint.output)
                .is_some_and(|decision| decision.preserves_candidate())
            && checkpoint.output.get("task_id").and_then(Value::as_str) == Some(task.id.as_str())
    }) else {
        return match held_candidate(host, task, &prior_run_id)? {
            Preserved::None(reason) => Ok(local_claim_candidate(host, task, &prior_run_id)?
                .unwrap_or(Preserved::None(reason))),
            preserved => Ok(preserved),
        };
    };
    let evidence = &checkpoint.output;
    let (Some(branch), Some(head_sha)) = (
        input_string_field(evidence, "branch"),
        input_string_field(evidence, "head_sha"),
    ) else {
        return Ok(Preserved::None(Fresh::new(
            "no_candidate",
            format!("run '{prior_run_id}' recorded no candidate branch and head"),
        )));
    };
    let candidate = Candidate {
        run_id: Some(prior_run_id.clone()),
        branch,
        head_sha: head_sha.clone(),
        // [ORB-14905] A hold carried its candidate to `origin` too, which
        // still serves it once this host's branch or worktree is gone.
        durable_ref: input_string_field(evidence, "durable_ref")
            .filter(|reference| valid_candidate_ref(reference)),
        failed_step_id: checkpoint.failed_step_id,
        needs_review_repair: FailureHandoffDecision::from_output(evidence)
            == Some(FailureHandoffDecision::BlockedReviewGate),
        held: false,
        claim: None,
        source_claim_id: None,
        source_machine_id: None,
        landing_handoff_id: None,
        published: false,
        pull_request: None,
        pull_request_head: None,
        interrupted_review: None,
        landing_stop: None,
        evidence_findings: None,
    };
    let recorded = input_string_field(evidence, "task_spec_digest");
    refuse_stale(host, task, candidate, Some(recorded.as_deref()))
}

/// [ORB-14450] The candidate the task's evidence hold kept from run
/// `prior_run_id`, when the task's latest decision is that hold's evidence
/// receipt, or [ORB-18660] the requeue to repair it after an owner evidence
/// run reported findings on it. A held run ends before the failure handoff,
/// so the hold artifact is what names the exact commit the evidence was
/// checked against.
fn held_candidate<H: RunLifecycle + ?Sized>(
    host: &H,
    task: &Task,
    prior_run_id: &str,
) -> Result<Preserved, OrbitError> {
    let none = || {
        Ok(Preserved::None(Fresh::new(
            "no_candidate",
            format!("run '{prior_run_id}' preserved no candidate for the task"),
        )))
    };
    let hold = host
        .get_task_artifacts(&task.id)?
        .into_iter()
        .find(|artifact| {
            artifact.path == REVIEW_EVIDENCE_HOLD_ARTIFACT
                && artifact.created_by.as_deref() == Some("system")
        })
        .and_then(|artifact| serde_json::from_slice::<ReviewEvidenceHold>(&artifact.content).ok())
        .filter(|hold| {
            hold.schema_version == 1
                && hold.run_id == prior_run_id
                && !hold.candidate.commit.trim().is_empty()
        });
    let Some(hold) = hold else {
        return none();
    };
    let evidence_findings = match held_decision(&host.get_task_history(&task.id)?, prior_run_id) {
        None => return none(),
        Some(HeldDecision::Received) => None,
        Some(HeldDecision::Findings) => Some(evidence_findings(host, task, prior_run_id)?),
    };
    let branch = host
        .read_run_state(prior_run_id)?
        .and_then(|state| {
            state
                .pipeline
                .get("worktree")
                .and_then(|worktree| input_string_field(worktree, "head_ref"))
        })
        .unwrap_or_default();
    let candidate = Candidate {
        run_id: Some(prior_run_id.to_string()),
        branch,
        head_sha: hold.candidate.commit,
        durable_ref: None,
        failed_step_id: REVIEW_VERDICT_STEP.to_string(),
        needs_review_repair: false,
        held: evidence_findings.is_none(),
        claim: None,
        source_claim_id: None,
        source_machine_id: None,
        landing_handoff_id: None,
        published: false,
        pull_request: None,
        pull_request_head: None,
        interrupted_review: None,
        landing_stop: None,
        evidence_findings,
    };
    // A hold from before spec provenance was released by a receipt that
    // checked the task's whole meaning; the fresh review reads the task as
    // it is now.
    let recorded = hold.task_spec_digest.as_deref().map(Some);
    refuse_stale(host, task, candidate, recorded)
}

/// [ORB-14603] What an owner-local run resumes when the task's prior run
/// executed on another machine: the candidate the owner kept from the task's
/// last claim, never anything this machine's run store holds under that
/// run's id.
fn foreign_candidate<H: ReviewGate + ?Sized>(
    host: &H,
    task: &Task,
    foreign: &ForeignRun,
) -> Result<Preserved, OrbitError> {
    Ok(match host.kept_claim_candidate(&task.id)? {
        Some(kept) => kept_candidate(kept)?,
        None => Preserved::None(Fresh::new(
            "no_candidate",
            format!(
                "run '{}' on machine '{}' preserved no candidate the owner kept for the task",
                foreign.run_id, foreign.machine_id
            ),
        )),
    })
}

/// [ORB-14603] The candidate the owner kept from the claim whose leaf was
/// this machine's run `prior_run_id`, when that leaf left no failure handoff.
fn local_claim_candidate<H: ReviewGate + ?Sized>(
    host: &H,
    task: &Task,
    prior_run_id: &str,
) -> Result<Option<Preserved>, OrbitError> {
    let local = host.local_machine_id();
    host.kept_claim_candidate(&task.id)?
        .filter(|kept| {
            local.as_deref() == Some(kept.machine_id.as_str())
                && kept.candidate.source_run_id.as_deref() == Some(prior_run_id)
        })
        .map(kept_candidate)
        .transpose()
}

/// A candidate the owner kept from a claim, or why it refused it.
fn kept_candidate(kept: KeptClaimCandidate) -> Result<Preserved, OrbitError> {
    let KeptClaimCandidate {
        claim_id,
        machine_id,
        candidate,
        fresh,
    } = kept;
    let source = format!("claim '{claim_id}' on machine '{machine_id}'");
    let reference = serde_json::to_value(&candidate).map_err(|error| {
        OrbitError::Execution(format!(
            "candidate_resume: candidate kept from {source} is unreadable: {error}"
        ))
    })?;
    let Some(candidate) = claim_candidate(
        &reference,
        Some(ClaimSource {
            claim_id,
            machine_id,
        }),
    ) else {
        return Ok(Preserved::None(Fresh::new(
            "no_candidate",
            format!("{source} kept no candidate branch and head"),
        )));
    };
    let Some((reason, detail)) = fresh else {
        return Ok(Preserved::Usable(candidate));
    };
    let code = match reason {
        CandidateFreshReason::NotDurable => "not_durable",
        CandidateFreshReason::SpecChanged => "spec_changed",
        CandidateFreshReason::Discarded => "candidate_discarded",
    };
    let reason = Fresh::new(
        code,
        format!("candidate {} from {source}: {detail}", candidate.head_sha),
    );
    Ok(Preserved::Refused(candidate, reason))
}

/// Whether the latest status decision in `history` released held run
/// `run_id`, and how. Admission into this run is not a decision.
fn held_decision(history: &[TaskHistoryEntry], run_id: &str) -> Option<HeldDecision> {
    let entry = history.iter().rev().find(|entry| {
        entry.event == REVIEW_EVIDENCE_RECEIVED_EVENT
            || entry.event == REVIEW_EVIDENCE_FINDINGS_EVENT
            || entry
                .to_status
                .is_some_and(|status| status != TaskStatus::InProgress)
    })?;
    let decision = match entry.event.as_str() {
        REVIEW_EVIDENCE_RECEIVED_EVENT => HeldDecision::Received,
        REVIEW_EVIDENCE_FINDINGS_EVENT => HeldDecision::Findings,
        _ => return None,
    };
    entry
        .note
        .as_deref()
        .and_then(ReviewGateHistoryNote::from_text)
        .is_some_and(|parsed| parsed.run_id == run_id)
        .then_some(decision)
}

/// [ORB-18660] The repair output for a held candidate an owner evidence run
/// reported findings on: the system-written findings for held run `run_id`,
/// or where to find them when that record is unreadable.
fn evidence_findings<H: RunLifecycle + ?Sized>(
    host: &H,
    task: &Task,
    run_id: &str,
) -> Result<String, OrbitError> {
    let findings = host
        .get_task_artifacts(&task.id)?
        .into_iter()
        .find(|artifact| {
            artifact.path == REVIEW_EVIDENCE_FINDINGS_ARTIFACT
                && artifact.created_by.as_deref() == Some("system")
        })
        .and_then(|artifact| {
            serde_json::from_slice::<ReviewEvidenceFindings>(&artifact.content).ok()
        })
        .filter(|findings| findings.schema_version == 1 && findings.hold_run_id == run_id);
    let lead = "The owner's evidence run reported findings on this held candidate, so it was \
                not approved; it is applied onto the current base. Repair the candidate rather \
                than re-implementing it: fix each finding at its location, or show in the \
                execution summary why it is a false positive, keep what is already done, and \
                rerun the focused checks the repair touches.";
    let Some(findings) = findings else {
        return Ok(format!(
            "{lead} The findings record `{REVIEW_EVIDENCE_FINDINGS_ARTIFACT}` is unreadable; \
             read the owner evidence fulfilment comment on task {} and the check's log artifact.",
            task.id
        ));
    };
    let mut summary = findings.summary_text();
    let room = MAX_REPAIR_OUTPUT_BYTES - 1024;
    if summary.len() > room {
        summary.truncate(floor_char_boundary(&summary, room));
        summary.push_str(&format!(
            "\n[… cut; `{REVIEW_EVIDENCE_FINDINGS_ARTIFACT}` lists every summarized result]"
        ));
    }
    Ok(format!(
        "{lead} Evidence run '{}' on candidate {} reported:\n\n{}",
        findings.run_id,
        findings.candidate.commit,
        summary.trim_end()
    ))
}

/// Refuse `candidate` when an operator discarded it since its run began, or
/// the task's description or acceptance criteria changed since
/// `recorded_spec` was taken. `Some(None)` is a record that should carry a
/// spec digest and does not; `None` is one that never did.
fn refuse_stale<H: RunLifecycle + ?Sized>(
    host: &H,
    task: &Task,
    candidate: Candidate,
    recorded_spec: Option<Option<&str>>,
) -> Result<Preserved, OrbitError> {
    let head_sha = &candidate.head_sha;
    let display_run_id = candidate.display_run_id();
    // The operator escape hatch: a discard recorded since that run began.
    let source_started = match candidate.run_id.as_deref() {
        Some(run_id) => host.get_job_run(run_id)?.map(|run| run.created_at),
        None => None,
    };
    let discarded = host.get_task_history(&task.id)?.iter().any(|entry| {
        entry.event == CANDIDATE_DISCARDED_EVENT
            && source_started.is_none_or(|started| entry.at >= started)
    });
    if discarded {
        let reason = Fresh::new(
            "candidate_discarded",
            format!("an operator discarded candidate {head_sha} from run '{display_run_id}'"),
        );
        return Ok(Preserved::Refused(candidate, reason));
    }
    if recorded_spec == Some(None) {
        let reason = Fresh::new(
            "spec_unrecorded",
            format!("candidate {head_sha} from run '{display_run_id}' predates spec provenance"),
        );
        return Ok(Preserved::Refused(candidate, reason));
    }
    if recorded_spec
        .flatten()
        .is_some_and(|digest| !task.spec_digest_matches(digest))
    {
        let reason = Fresh::new(
            "spec_changed",
            format!(
                "the task's description or acceptance criteria changed since run '{display_run_id}' \
                 produced candidate {head_sha}"
            ),
        );
        return Ok(Preserved::Refused(candidate, reason));
    }
    Ok(Preserved::Usable(candidate))
}

/// [ORB-14261] Resume the candidate a repair claim carries: the one whose
/// owner landing stopped on its base. Unlike a kept candidate it must not be
/// dropped, so a candidate that cannot be restored fails the leaf.
fn claim_repair_resume<H: RunLifecycle + ReviewGate + HostEnvironment + ?Sized>(
    host: &H,
    run_id: &str,
    task_id: &str,
    repair: &Value,
    workspace_path: &Path,
    base_sha: &str,
) -> Result<Value, OrbitError> {
    let bound_claim = validate_worker_claim(host, task_id, run_id)?;
    let process_env = &host.run_settings().execution.delivery;
    let (Some(branch), Some(head_sha)) = (
        input_string_field(repair, "branch"),
        input_string_field(repair, "head_sha"),
    ) else {
        return Err(OrbitError::InvalidInput(
            "candidate_resume: claim_repair requires the candidate's branch and head_sha"
                .to_string(),
        ));
    };
    let stopped = input_string_field(repair, "stop_evidence")
        .unwrap_or_else(|| "the owner's landing stopped on its base".to_string());
    let candidate = Candidate {
        run_id: None,
        branch,
        head_sha,
        durable_ref: None,
        failed_step_id: "landing".to_string(),
        needs_review_repair: false,
        held: false,
        claim: None,
        source_claim_id: input_string_field(repair, "repairs_claim_id"),
        source_machine_id: None,
        landing_handoff_id: input_string_field(repair, "handoff_id"),
        published: false,
        pull_request: None,
        pull_request_head: None,
        interrupted_review: None,
        landing_stop: Some(stopped.clone()),
        evidence_findings: None,
    };
    let pending_identity = bound_claim.then(|| {
        PendingClaimedResumeIdentity::for_candidate(
            PendingClaimedResumeKind::ClaimRepair,
            run_id,
            task_id,
            base_sha,
            &candidate,
        )
    });
    let outcome = match pending_identity
        .as_ref()
        .map(|identity| pending::load_verified(process_env, workspace_path, identity))
        .transpose()?
        .flatten()
    {
        Some(outcome) => outcome,
        None => {
            let outcome = match apply(
                process_env,
                &candidate,
                &candidate.head_sha,
                workspace_path,
                base_sha,
            )? {
                Applied::Refused(reason) => {
                    return Err(OrbitError::Execution(format!(
                        "candidate_resume: repair candidate {} could not be restored: {reason}",
                        candidate.head_sha
                    )));
                }
                Applied::Conflict { paths, output } => Outcome::Repair(json!({
                    "trigger": "conflict",
                    "conflicting_paths": paths,
                    "output": tail(&format!(
                        "The owner's landing of this candidate stopped: {stopped}\n\n{output}"
                    )),
                })),
                Applied::Clean => Outcome::Repair(json!({
                    "trigger": "landing",
                    "output": tail(&format!(
                        "The owner's landing of this candidate stopped: {stopped}\n\nIt applied cleanly \
                         onto the current base {base_sha}; confirm it still meets the acceptance \
                         criteria there."
                    )),
                })),
                Applied::AlreadyPresent => Outcome::Repair(json!({
                    "trigger": "landing",
                    "output": tail(&format!(
                        "The owner's landing of this candidate stopped: {stopped}\n\nIts changes are \
                         already present on the current base {base_sha}; confirm they still meet the \
                         acceptance criteria there."
                    )),
                })),
            };
            if let Some(identity) = pending_identity {
                pending::save(process_env, workspace_path, identity, &outcome)?;
            }
            outcome
        }
    };
    if bound_claim {
        record_for_task(host, task_id, run_id, &candidate, &outcome)?;
        pending::clear(process_env, workspace_path);
    }
    tracing::info!(target: "orbit_engine::executor::automation::vcs::candidate_resume",
        head_sha = %candidate.head_sha,
        branch = %candidate.branch,
        outcome = outcome_name(&outcome),
        "candidate resume for a repair claim"
    );
    let mut resumed = output(&outcome, None, base_sha);
    resumed["source_branch"] = json!(candidate.branch);
    resumed["source_sha"] = json!(candidate.head_sha);
    Ok(resumed)
}
