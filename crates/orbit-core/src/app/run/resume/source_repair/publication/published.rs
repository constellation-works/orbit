use super::*;

/// Whether `step_id` (such as `landing_push` or `re_push`) ran and left a
/// record. A step its `when:` skipped (for instance under review policy `none`
/// or when a review made no fix) is checkpointed as `Success` with
/// `Value::Null` and listed in `skipped_steps`, and terminal compaction clears
/// `skipped_steps` on `success` and `cancelled`. Either shape means nothing
/// was published; a `Success` step whose output is missing altogether or
/// non-null still counts as recorded so tampering or unauthenticated later
/// publications stay refused.
fn step_publication_recorded(job: &JobV2, state: &PipelineState, step_id: &str) -> bool {
    if state.pipeline.get(step_id).is_some_and(|v| !v.is_null()) {
        return true;
    }
    let Some(index) = job
        .steps
        .iter()
        .position(|step| step.id == step_id)
        .map(|idx| idx as u32)
    else {
        return false;
    };
    if state.step_output(index).is_some_and(|v| !v.is_null()) {
        return true;
    }
    if state.skipped_steps.contains(&index) {
        return false;
    }
    if state.step_states.get(&index) != Some(&JobRunState::Success) {
        return false;
    }
    let null_skip = state.step_output(index) == Some(&Value::Null)
        || state.pipeline.get(step_id) == Some(&Value::Null);
    !null_skip
}

fn landing_push_recorded(job: &JobV2, state: &PipelineState) -> bool {
    step_publication_recorded(job, state, "landing_push")
}

pub(in crate::app::run::resume::source_repair) fn published_head<'a>(
    job: &JobV2,
    state: &'a PipelineState,
    checkpoint: &impl Fn(&str, &str) -> Result<&'a Value, OrbitError>,
    source_state: JobRunState,
    (implementation, push): (&'a str, &'a Value),
    binding: ReviewBinding<'_>,
    repo: &std::path::Path,
) -> Result<&'a str, OrbitError> {
    let ReviewBinding { branch, base, .. } = binding;
    let initial = reviewed_head(job, state, checkpoint, false, implementation, binding, repo)?;
    if field(push, "local_sha")? != initial {
        // The pushed head is not the reviewed one. The publication stays
        // refused and waits for an operator to inspect explicit source repair
        // or discard the candidate, so the run holds instead of failing
        // [ORB-29909].
        return Err(refuse_operator_decision(
            "initial publication lacks authenticated review provenance",
        ));
    }
    let landing_push_done = landing_push_recorded(job, state);
    // A stopped run that published nothing after `initial` left the PR and
    // origin branch there. Its failure receipt names the landing step that
    // failed; `preserved_landing_review_head` authenticates any repair tip the
    // handoff preserved separately, and the successor validates it afresh.
    let failed_landing_step = (source_state != JobRunState::Success && !landing_push_done)
        .then(|| {
            state
                .failure_activity_checkpoint
                .as_ref()
                .map(|receipt| receipt.failed_step_id.as_str())
        })
        .flatten();
    // A failed `landing_push` recorded no output or step success.
    let failed_landing_push = failed_landing_step == Some("landing_push");
    // A settled reviewer correction whose host revalidation failed was never
    // certified, so no `landing_review_validate` success can be demanded of
    // it; the settlement itself must still authenticate.
    if failed_landing_step == Some("landing_review_validate") {
        if settled_correction(state, checkpoint, true, initial, base, repo)?.is_none() {
            return Err(refuse(
                "failed review revalidation lacks a settled reviewer correction",
            ));
        }
        correction_definition(job, true)?;
        let validate = job
            .steps
            .iter()
            .position(|step| step.id == "landing_review_validate");
        if validate.is_some_and(|index| {
            state.step_states.get(&(index as u32)) == Some(&JobRunState::Success)
        }) {
            return Err(refuse(
                "failed review revalidation is recorded as successful",
            ));
        }
        return Ok(initial);
    }
    let head = reviewed_head(job, state, checkpoint, true, initial, binding, repo)?;
    // A later publication must never be accepted without a settled correction,
    // even if a corrupted output happens to repeat the initial published head.
    if landing_push_done || (head != initial && !failed_landing_push) {
        if head == initial {
            return Err(refuse(
                "later publication lacks an authenticated reviewer correction",
            ));
        }
        let publication = checkpoint("landing_push", "git_push")?;
        require_input(
            job,
            "landing_push",
            "lease_remote_sha",
            "{{ steps.push.output.local_sha }}",
        )?;
        require_input(
            job,
            "landing_push",
            "pr_number",
            "{{ steps.pr_open.output.pr_number }}",
        )?;
        if field(publication, "phase")? != "push"
            || field(publication, "branch")? != branch
            || field(publication, "local_sha")? != head
            || field(publication, "remote_sha_before")? != initial
        {
            return Err(refuse("review publication branch, head or lease disagrees"));
        }
        return Ok(head);
    }
    Ok(if failed_landing_push { initial } else { head })
}

/// The host failure handoff envelope both reviewer attestations authenticate
/// before reading their own payload. The resolved `pr_failure_handoff` action
/// and the receipt's activity must name that handoff; its output must bind
/// this run, task, phase, decision and preserved candidate, and its failed step
/// must be the receipt's own. `failed_step_ok` is the caller's eligibility for
/// that step. An unrecognized host action and a mismatched receipt are refused
/// with distinct reasons, and the caller words the receipt refusal.
fn failure_handoff_envelope(
    job: &JobV2,
    receipt: &FailureActivityCheckpoint,
    (source_id, task): (&str, &Task),
    failed_step_ok: bool,
    receipt_refusal: &'static str,
) -> Result<(), &'static str> {
    if !super::handoff::routes_failure_handoff(job, receipt) {
        return Err("not the host failure handoff");
    }
    let output = &receipt.output;
    if !failed_step_ok
        || output["failed_step_id"] != receipt.failed_step_id
        || output["phase"] != "failure_handoff"
        || FailureHandoffDecision::from_output(output)
            != Some(FailureHandoffDecision::LandingReviewFailure)
        || output["candidate_preserved"] != true
        || output["handoff_run_id"] != source_id
        || output["task_id"] != task.id.as_str()
        || !output["task_spec_digest"]
            .as_str()
            .is_some_and(|digest| task.spec_digest_matches(digest))
    {
        return Err(receipt_refusal);
    }
    Ok(())
}

/// [ORB-25671] The reviewer commit an incomplete before-landing review left
/// on the published head, when this run's own failure handoff attests that
/// it pushed exactly that commit onto `published`: the head the branch and
/// pull request now carry. The push certifies nothing about the commit, so
/// the successor delivery validates it. Any fresh independent review follows
/// that delivery's selected review policy, which may be off.
///
/// `None` when the handoff pushed nothing (no receipt, no reviewer commit,
/// or a push it could not make), which keeps `published` and every refusal
/// for a branch that moved anyway. A receipt that claims a push but does not
/// bind this run, task, branch, failed settlement and published head is
/// refused rather than ignored.
pub(in crate::app::run::resume::source_repair) fn incomplete_review_pushed_head<'a>(
    job: &JobV2,
    state: &'a PipelineState,
    source: (&str, &Task),
    branch: &str,
    published: &str,
    repo: &std::path::Path,
) -> Result<Option<&'a str>, OrbitError> {
    let Some(receipt) = state.failure_activity_checkpoint.as_ref() else {
        return Ok(None);
    };
    let output = &receipt.output;
    let Some(push) = output.get("reviewer_push").filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    if matches!(
        push.get("decision").and_then(Value::as_str),
        Some("no_reviewer_commit" | "push_failed")
    ) {
        return Ok(None);
    }
    let disagrees = |what: &str| {
        refuse_operator_decision(format!(
            "the failure handoff's reviewer push attestation disagrees ({what}); the retained \
             branch is not an attested reviewer correction of the published head"
        ))
    };
    failure_handoff_envelope(
        job,
        receipt,
        source,
        receipt.failed_step_id == LANDING_SETTLE,
        "not this run's and task's incomplete before-landing review",
    )
    .map_err(&disagrees)?;
    let settle = job.steps.iter().position(|step| step.id == LANDING_SETTLE);
    let opened = job.steps.iter().position(|step| step.id == "pr_open");
    let (Some(settle), Some(opened)) = (settle, opened) else {
        return Err(disagrees("the definition has no before-landing settlement"));
    };
    if settle <= opened
        || state.step_states.get(&(settle as u32)) == Some(&JobRunState::Success)
        || [LANDING_SETTLE, "landing_push"]
            .iter()
            .any(|id| state.pipeline.get(*id).is_some_and(|v| !v.is_null()))
    {
        return Err(disagrees("the before-landing review settled or published"));
    }
    let pushed = push.get("local_sha").and_then(Value::as_str).unwrap_or("");
    if push["phase"] != "push"
        || push["decision"] != "performed_fast_forward"
        || push["branch"] != branch
        || push["published_head_sha"] != published
        || push["remote_sha_before"] != published
        || !observation::is_exact_sha(pushed)
        || pushed == published
        || !observation::is_git_ancestor(repo, published, pushed)?
    {
        return Err(disagrees(
            "it is not a fast-forward of the published head on this branch",
        ));
    }
    Ok(Some(pushed))
}

/// Read and authenticate `reviewer_preservation` recorded by `pr_failure_handoff`
/// for a non-accept or failed-push before-landing review (`reject`,
/// `landing_review` timeout, `landing_review_validate` failure, or failed
/// `landing_push`).
pub(in crate::app::run::resume::source_repair) fn preserved_landing_review_head(
    job: &JobV2,
    state: &PipelineState,
    source: (&str, &Task),
    published: &str,
    repo: &std::path::Path,
) -> Result<Option<PreservedReviewTip>, OrbitError> {
    let Some(receipt) = state.failure_activity_checkpoint.as_ref() else {
        return Ok(None);
    };
    let output = &receipt.output;
    let Some(preserved) = output.get("reviewer_preservation").filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    if matches!(
        preserved.get("decision").and_then(Value::as_str),
        Some("no_reviewer_commit" | "commit_refused" | "preserve_failed" | "unavailable")
    ) {
        return Ok(None);
    }
    let disagrees = |what: &str| {
        refuse_operator_decision(format!(
            "the failure handoff's reviewer preservation attestation disagrees ({what}); the \
             preserved commit is not an attested reviewer repair of the published head"
        ))
    };
    const LANDING_STEPS: &[&str] = &[
        "landing_review_gate_admit",
        "landing_review",
        "landing_review_gate_settle",
        "landing_review_validate",
        "landing_push",
    ];
    failure_handoff_envelope(
        job,
        receipt,
        source,
        LANDING_STEPS.contains(&receipt.failed_step_id.as_str()),
        "not this run's and task's non-accept before-landing review",
    )
    .map_err(&disagrees)?;
    let (source_id, task) = source;
    let opened = job.steps.iter().position(|step| step.id == "pr_open");
    let failed_step_pos = job
        .steps
        .iter()
        .position(|step| step.id == receipt.failed_step_id);
    let Some((open_idx, fail_idx)) = opened.zip(failed_step_pos) else {
        return Err(disagrees("the definition places the review before PR open"));
    };
    if fail_idx <= open_idx {
        return Err(disagrees("the definition places the review before PR open"));
    }
    if receipt.failed_step_id == "landing_push"
        && !matches!(&job.steps[fail_idx].body, JobV2StepBody::Target(t)
            if matches!(&t.spec, ActivityV2Spec::Deterministic(s) if s.action == "git_push"))
    {
        return Err(disagrees("landing_push is not the host git_push action"));
    }
    if landing_push_recorded(job, state) {
        return Err(disagrees("the before-landing review already landed"));
    }
    let commit_sha = preserved
        .get("commit_sha")
        .and_then(Value::as_str)
        .unwrap_or("");
    let durable_ref = preserved.get("ref").and_then(Value::as_str).unwrap_or("");
    let expected_ref = format!("refs/orbit/candidates/{}/{source_id}", task.id);
    if preserved["decision"] != "preserved"
        || preserved["published_head_sha"] != published
        || durable_ref != expected_ref
        || !observation::is_exact_sha(commit_sha)
        || commit_sha == published
        || !observation::resolves_to_commit(repo, commit_sha)?
        || !observation::is_git_ancestor(repo, published, commit_sha)?
    {
        return Err(disagrees(
            "it is not an attested preservation commit descending from the published head",
        ));
    }
    // A settled correction that failed revalidation or publication is
    // preserved exactly as the settlement attributed it.
    if matches!(
        receipt.failed_step_id.as_str(),
        "landing_review_validate" | "landing_push"
    ) && state
        .pipeline
        .get(LANDING_SETTLE)
        .and_then(|v| v.get("reviewed_head_sha"))
        .and_then(Value::as_str)
        != Some(commit_sha)
    {
        return Err(disagrees(
            "it is not the settled before-landing reviewer repair",
        ));
    }
    Ok(Some(PreservedReviewTip {
        head: commit_sha.to_string(),
        durable_ref: durable_ref.to_string(),
    }))
}

/// Authenticate an unpublished local completion-repair commit recorded by
/// `complete_pr` for re-review (`re_review_required: true`) when `re_push`
/// has not published it yet.
///
/// An out-of-run auto-fix check repair or conflict rebase on a reviewed head
/// leaves the local branch at the validated repair commit while `origin` and
/// the PR stay at `published`. When the re-review rejects it and holds the run,
/// this authenticates that exact local commit so source repair or requeue can
/// carry it forward without pushing an unreviewed head.
pub(in crate::app::run::resume::source_repair) fn unpublished_completion_repair_tip(
    job: &JobV2,
    state: &PipelineState,
    source_state: JobRunState,
    branch: &str,
    base_branch: &str,
    published: &str,
    repo: &std::path::Path,
) -> Result<Option<CompletionRepairTip>, OrbitError> {
    if source_state == JobRunState::Success {
        return Ok(None);
    }
    let Some(raw) = state
        .pipeline
        .get("complete_pr")
        .filter(|value| !value.is_null())
    else {
        return Ok(None);
    };
    if raw.get("re_review_required").and_then(Value::as_bool) != Some(true) {
        return Ok(None);
    }
    if step_publication_recorded(job, state, "re_push") {
        return Ok(None);
    }
    let complete = observation::authenticated_checkpoint(job, state, "complete_pr", "pr_complete")?;
    let disagrees = |what: &str| {
        refuse_operator_decision(format!(
            "the completion re-review checkpoint disagrees ({what}); the local repair head is \
             not an attested completion repair of the published head"
        ))
    };
    let Some(rebased) = complete.get("rebased").filter(|value| value.is_object()) else {
        return Err(disagrees("missing rebased payload"));
    };
    let tip = rebased
        .get("head_sha")
        .and_then(Value::as_str)
        .unwrap_or("");
    let rebased_base = rebased
        .get("base_sha")
        .and_then(Value::as_str)
        .unwrap_or("");
    if complete.get("phase").and_then(Value::as_str) != Some("complete")
        || rebased.get("head").and_then(Value::as_str) != Some(branch)
        || rebased.get("base").and_then(Value::as_str) != Some(base_branch)
        || rebased.get("head_sha_before").and_then(Value::as_str) != Some(published)
        || rebased.get("remote_sha_before").and_then(Value::as_str) != Some(published)
        || !observation::is_exact_sha(tip)
        || tip == published
        || !observation::is_exact_sha(rebased_base)
        || !observation::resolves_to_commit(repo, tip)?
        || !observation::resolves_to_commit(repo, rebased_base)?
    {
        return Err(disagrees(
            "rebased identity does not bind this branch and published head",
        ));
    }
    let ancestor = match rebased.get("rewritten").and_then(Value::as_bool) {
        Some(false) => {
            if !observation::is_git_ancestor(repo, published, tip)? {
                return Err(disagrees(
                    "non-rewritten repair does not descend from published head",
                ));
            }
            published.to_string()
        }
        Some(true) => {
            if !observation::is_git_ancestor(repo, rebased_base, tip)? {
                return Err(disagrees(
                    "rewritten repair does not descend from rebased base",
                ));
            }
            rebased_base.to_string()
        }
        None => return Err(disagrees("missing rewritten flag")),
    };
    Ok(Some(CompletionRepairTip {
        head: tip.to_string(),
        ancestor,
    }))
}

/// The unpublished local completion-repair head recorded on `state` when
/// `complete_pr` requested re-review and `re_push` never recorded output.
/// Diagnostic only (for refusal messages); admission authenticates it in full.
pub(in crate::app::run::resume::source_repair) fn recorded_unpublished_completion_head(
    state: &PipelineState,
) -> Option<String> {
    if state.pipeline.get("re_push").is_some_and(|v| !v.is_null()) {
        return None;
    }
    let complete = state.pipeline.get("complete_pr")?;
    if complete.get("re_review_required").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    complete
        .get("rebased")?
        .get("head_sha")?
        .as_str()
        .filter(|sha| observation::is_exact_sha(sha))
        .map(str::to_string)
}
