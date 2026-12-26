use orbit_common::OrbitError;
use orbit_common::security::release::sha256_hex;
use orbit_engine::RunLifecycle;
use orbit_engine::TaskAutomationUpdate;
use orbit_types::workflow::handoff::{HandoffArtifactRef, HandoffReviewEvidence};
use orbit_types::workflow::{
    REVIEW_GATE_ARTIFACT, REVIEW_LANDING_DECISION_PENDING, REVIEW_MANIFEST_ARTIFACT,
    REVIEW_PR_MERGED_OUTSIDE_ORBIT, REVIEW_REPORT_ARTIFACT, ReviewCertificate, ReviewGateAdmitted,
    ReviewGateHistoryEvent, ReviewGateHistoryNote, ReviewManifest, ReviewTiming,
};
use serde_json::{Value, json};

use super::model::Settled;
use crate::app::review::CargoOwners;
use crate::app::review::evidence::evidence_hold;
use crate::app::review::evidence::evidence_only;
use crate::app::review::gate::context::GateContext;
use crate::app::review::gate::judgement::review_fixes_section;
use crate::app::task;
use crate::app::task::EngineHostPort;
use crate::runtime::Host;
use crate::runtime::Run;
use crate::runtime::Stored;

/// The settlement of a gate that did not apply, for `reason`.
pub(super) fn not_required(reason: Option<String>) -> Value {
    json!({
        "gate": "not_required",
        "reason": reason,
        "reviewed_head_sha": "",
        // [ORB-22808] Always empty: selective review was removed. Kept until
        // 2026-12-08 for a run whose job definition still forwards them.
        "selective_selection_head_sha": "",
        "selective_receipt": null,
        "reviewed_base_sha": "",
        "reviewer_fixed": false,
        "review_fixes": "",
        "owed_hosted_checks": [],
        // Always present: a claimed leaf's handoff forwards it typed.
        "handoff_evidence": null,
    })
}

/// What a settled-without-approval review leaves the candidate waiting for.
/// A before-landing PR that already merged outside Orbit [ORB-26599] waits
/// for no decision, so its refusal omits the pending-decision marker that
/// would hold the run for one.
pub(super) fn candidate_standing(
    runtime: &Host,
    context: &GateContext,
    admitted: &ReviewGateAdmitted,
) -> String {
    if admitted.timing != ReviewTiming::BeforeLanding {
        return "the candidate stays unpublished until a recorded decision resumes delivery"
            .to_string();
    }
    let merged = context
        .tasks
        .first()
        .and_then(|task| super::external_merge::merged_outside_orbit(runtime, context, task));
    match merged {
        Some(merge) => format!(
            "{REVIEW_PR_MERGED_OUTSIDE_ORBIT} as {}, so the verdict gates nothing and no \
             decision is pending; any reviewer commit stays only in the worktree {}",
            merge.merge_commit, merge.worktree
        ),
        None => REVIEW_LANDING_DECISION_PENDING.to_string(),
    }
}

pub(super) fn settled_outcome(
    runtime: &Run,
    context: &GateContext,
    certificate: ReviewCertificate,
) -> Result<Settled, OrbitError> {
    // An owner before-landing run already promoted its task to review and
    // leaves the PR open for a recorded decision. A claimed leaf has not
    // handed off yet: its owner's task is still in progress, so unavailable
    // evidence must release the claim with the same hold as before-PR review.
    let holds_evidence = context.claimed
        || context
            .admission
            .as_ref()
            .is_none_or(|admission| !admission.gates_landing());
    if !certificate.verdict.passed() {
        for task_id in context.task_ids.iter().filter(|_| holds_evidence) {
            if let Some(hold) = evidence_hold(runtime.stored(), task_id)?.filter(|hold| {
                hold.schema_version == 1
                    && evidence_only(
                        &certificate,
                        &hold.requirements,
                        &CargoOwners::at(
                            &context.workspace_path,
                            &certificate.final_candidate.tree,
                        ),
                    )
                    && hold.attempt_id == certificate.attempt_id
                    && hold.candidate == certificate.final_candidate
                    && hold.task_meaning_digest == certificate.task_meaning_digest
            }) {
                runtime.engine_host().apply_task_automation_update(
                    task_id,
                    TaskAutomationUpdate {
                        expected_status: Some(orbit_types::task::TaskStatus::InProgress),
                        status: Some(orbit_types::task::TaskStatus::InProgress),
                        status_event: Some(
                            ReviewGateHistoryEvent::AwaitingEvidence.as_str().into(),
                        ),
                        status_note: Some(ReviewGateHistoryNote::awaiting_evidence_text(
                            &context.run_id,
                            &hold.candidate.commit,
                            None,
                        )),
                        ..Default::default()
                    },
                )?;
                return Ok(Settled::AwaitingEvidence(Box::new(hold)));
            }
        }
        if !certificate.baseline_red.is_empty() {
            return Ok(Settled::BaselineRed(Box::new(certificate)));
        }
        return Ok(Settled::Blocked(Box::new(certificate)));
    }
    apply_mutation_proposals(runtime, context, &certificate)?;
    let published = published_head(runtime.stored(), context)?;
    let withhold_text = context.withholds_task_text(runtime.stored());
    let mut output = passed_output(&certificate, published.as_deref(), withhold_text);
    if context.claimed {
        output["handoff_evidence"] =
            serde_json::to_value(handoff_evidence(runtime.stored(), context, &certificate)?)
                .map_err(|error| {
                    OrbitError::Execution(format!("serialize review evidence: {error}"))
                })?;
    }
    Ok(Settled::Passed(output))
}

/// [granted-tools §4] Apply the mutation proposals this passed attempt's
/// manifest put in front of its reviewer, once each, before anything is
/// published or landed. A replayed settlement retries only what no applied
/// receipt covers. A claimed leaf applies nothing: its review read none, and
/// a live change is never made from a follower.
fn apply_mutation_proposals(
    runtime: &Run,
    context: &GateContext,
    certificate: &ReviewCertificate,
) -> Result<(), OrbitError> {
    if context.claimed {
        return Ok(());
    }
    let Some(task_id) = context.task_ids.first() else {
        return Ok(());
    };
    let reviewed = task::get_task_artifact(runtime.stored(), task_id, REVIEW_MANIFEST_ARTIFACT)?
        .and_then(|artifact| serde_json::from_slice::<ReviewManifest>(&artifact.content).ok())
        .filter(|manifest| manifest.attempt_id == certificate.attempt_id)
        .map(|manifest| manifest.mutation_proposals)
        .unwrap_or_default();
    task::apply_reviewed_mutation_proposals(
        runtime,
        &context.run_id,
        &certificate.attempt_id,
        &context.task_ids,
        &reviewed,
    )?;
    Ok(())
}

/// The before-PR evidence a claimed leaf hands off [ORB-13908]: the passed
/// verdict and the digests of the certificate, manifest and report the
/// owner holds for its task, which it re-reads and checks at acceptance.
fn handoff_evidence(
    runtime: &Stored,
    context: &GateContext,
    certificate: &ReviewCertificate,
) -> Result<HandoffReviewEvidence, OrbitError> {
    let task_id = context
        .task_ids
        .first()
        .ok_or_else(|| OrbitError::Execution("review evidence names no task".to_string()))?;
    let reference = |path: &str| -> Result<Option<HandoffArtifactRef>, OrbitError> {
        Ok(
            task::get_task_artifact(runtime, task_id, path)?.map(|artifact| HandoffArtifactRef {
                path: path.to_string(),
                sha256: sha256_hex(&artifact.content),
            }),
        )
    };
    let certificate_ref = reference(REVIEW_GATE_ARTIFACT)?.ok_or_else(|| {
        OrbitError::Execution(format!(
            "review_gate_stale: the owner holds no {REVIEW_GATE_ARTIFACT} for task '{task_id}'"
        ))
    })?;
    // [ORB-14478] Pin every host run the verdict counted: its result, then
    // its log.
    let host_evidence = certificate
        .host_evidence
        .iter()
        .filter(|record| record.passed)
        .flat_map(|record| [record.artifact.as_deref(), record.log_artifact.as_deref()])
        .map(|path| {
            let path = path.ok_or_else(|| {
                OrbitError::Execution(
                    "review_gate_stale: a passed host run names no result or log".to_string(),
                )
            })?;
            reference(path)?.ok_or_else(|| {
                OrbitError::Execution(format!(
                    "review_gate_stale: the owner holds no {path} for task '{task_id}'"
                ))
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(HandoffReviewEvidence {
        attempt_id: certificate.attempt_id.clone(),
        verdict: certificate.verdict,
        reviewed_head_sha: certificate.final_candidate.commit.clone(),
        reviewed_base_sha: certificate.base.commit.clone(),
        reviewer_commit: certificate
            .repair_commits
            .last()
            .map(|repair| repair.commit.clone()),
        reviewer_crew: certificate.reviewer.crew.clone(),
        reviewer_run_id: context.run_id.clone(),
        certificate: certificate_ref,
        artifacts: [REVIEW_MANIFEST_ARTIFACT, REVIEW_REPORT_ARTIFACT]
            .into_iter()
            .map(reference)
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .flatten()
            .collect(),
        host_evidence,
    })
}

/// The head a before-landing review's pull request already publishes: the
/// `push` step's recorded head. Read from the run's checkpoint, not a step
/// input, so a run that skipped `push` (a checked no-diff exemption) renders
/// no reference to it. `None` for any other review or a run with no record.
///
/// `None` too once completion recorded `re_review_required`: a completion
/// re-review reviews the head completion rebased or repaired, not the
/// initially pushed one, so ownership and `reviewer_fixed` follow that
/// round's reviewed candidate and its own repair commits.
fn published_head(runtime: &Stored, context: &GateContext) -> Result<Option<String>, OrbitError> {
    if !context
        .admission
        .as_ref()
        .is_some_and(|admission| admission.gates_landing())
    {
        return Ok(None);
    }
    Ok(runtime
        .stores()
        .jobs()
        .read_run_state(&context.run_id)?
        .and_then(|state| {
            let re_reviewing = ["complete_pr", "complete_reviewed_pr"].iter().any(|step| {
                state
                    .pipeline
                    .get(*step)
                    .and_then(|output| output.get("re_review_required"))
                    .and_then(Value::as_bool)
                    == Some(true)
            });
            if re_reviewing {
                return None;
            }
            state
                .pipeline
                .get("push")?
                .get("local_sha")?
                .as_str()
                .map(str::trim)
                .filter(|sha| !sha.is_empty())
                .map(ToOwned::to_owned)
        }))
}

/// What the PR steps read from an accept. `reviewer_fixed` gates the owner
/// revalidation and push of a head the pull request does not publish yet,
/// whose paths are checked from `implementation_head_sha`; `review_fixes` is
/// the PR body section, without the reviewer's own words when `withhold_text`.
///
/// With the published head supplied, that head is `implementation_head_sha` and
/// `reviewer_fixed` holds whenever the reviewed head differs from it, so an
/// earlier attempt's reviewer commit that this attempt only accepted is still
/// validated and pushed. Without it, the reviewed candidate and this attempt's
/// own repair commits decide.
fn passed_output(
    certificate: &ReviewCertificate,
    published_head: Option<&str>,
    withhold_text: bool,
) -> Value {
    let (implementation_head, unpublished) = match published_head {
        Some(published) => (published, published != certificate.final_candidate.commit),
        None => (
            certificate.reviewed_candidate.commit.as_str(),
            !certificate.repair_commits.is_empty(),
        ),
    };
    json!({
        "gate": "passed",
        "verdict": certificate.verdict.as_str(),
        "assurance": certificate.assurance.map(|assurance| assurance.as_str()),
        "attempt_id": certificate.attempt_id,
        "reviewed_head_sha": certificate.final_candidate.commit,
        // [ORB-22808] Always empty: selective review was removed. Kept until
        // 2026-12-08 for a run whose job definition still forwards them.
        "selective_selection_head_sha": "",
        "selective_receipt": null,
        "reviewed_base_sha": certificate.base.commit,
        "implementation_head_sha": implementation_head,
        "final_candidate_tree": certificate.final_candidate.tree,
        "implementation_commits": certificate.implementation_commits.iter().map(|c| &c.commit).collect::<Vec<_>>(),
        "repair_commits": certificate.repair_commits.iter().map(|c| &c.commit).collect::<Vec<_>>(),
        "reviewer_fixed": unpublished,
        "review_fixes": review_fixes_section(certificate, withhold_text).unwrap_or_default(),
        "owed_hosted_checks": certificate
            .owner_owed_evidence
            .iter()
            .filter_map(|owed| owed.hosted_check.as_deref())
            .collect::<Vec<_>>(),
        "findings": certificate.findings.len(),
        "consumed": certificate.consumed,
        "certificate_artifact": REVIEW_GATE_ARTIFACT,
        "known_red": certificate.known_red,
        "handoff_evidence": null,
    })
}
