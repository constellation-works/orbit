//! Authenticate head transitions between base synchronization and publication.

mod validation_repair;

use orbit_types::workflow::{FailureActivityCheckpoint, FailureHandoffDecision};

use super::*;

pub(super) use validation_repair::ValidationEvidence;

/// The before-landing settlement whose `incomplete` verdict the failure
/// handoff preserves by pushing the reviewer's commit.
const LANDING_SETTLE: &str = "landing_review_gate_settle";

/// The decision `candidate_validate` records when the workspace requires no
/// command: nothing ran, so it is never a pass.
const SKIPPED_NO_REQUIRED_COMMANDS: &str = "skipped_no_required_commands";

/// The publication a settled reviewer correction must bind, and whether the
/// workspace's required validation names any command it would owe.
#[derive(Clone, Copy, Debug)]
pub(super) struct ReviewBinding<'b> {
    pub(super) branch: &'b str,
    pub(super) base: &'b str,
    pub(super) owes_validation: bool,
}

impl<'b> ReviewBinding<'b> {
    /// Bind `branch` and `base` under `required`, the validation commands this
    /// host's reviewer revalidation would run now.
    pub(super) fn new(branch: &'b str, base: &'b str, required: &[String]) -> Self {
        Self {
            branch,
            base,
            owes_validation: !required.is_empty(),
        }
    }
}

/// Preserved non-accept before-landing reviewer commit `R` on a durable
/// candidate ref (`refs/orbit/candidates/<task>/<run>`), leaving `origin`
/// PR branch and PR head at `published`.
#[derive(Clone, Debug)]
pub(super) struct PreservedReviewTip {
    pub(super) head: String,
    pub(super) durable_ref: String,
}

/// An unpublished local repair commit recorded by `complete_pr` for re-review
/// (`re_review_required: true`) when `re_push` has not published it yet.
#[derive(Clone, Debug)]
pub(super) struct CompletionRepairTip {
    pub(super) head: String,
    /// Commit `head` must descend from: the published head when
    /// `rewritten == false` (a fast-forward check repair), or `rebased.base_sha`
    /// when `rewritten == true` (a conflict/base rebase).
    pub(super) ancestor: String,
}

/// The settlement, revalidation and publication step ids of one review layer.
fn review_steps(landing: bool) -> (&'static str, &'static str, &'static str) {
    if landing {
        (
            "landing_review_gate_settle",
            "landing_review_validate",
            "landing_push",
        )
    } else {
        ("review_gate_settle", "review_validate", "push")
    }
}

/// The reviewer correction a successful host settlement attributes to
/// `implementation`: `None` when the settlement leaves `implementation`
/// standing, otherwise the exact advancing reviewer head. The settlement
/// alone certifies nothing about that head; its host revalidation does.
fn settled_correction<'a>(
    state: &'a PipelineState,
    checkpoint: &impl Fn(&str, &str) -> Result<&'a Value, OrbitError>,
    landing: bool,
    implementation: &'a str,
    base: &str,
    repo: &std::path::Path,
) -> Result<Option<&'a str>, OrbitError> {
    if !observation::is_exact_sha(implementation) {
        return Err(refuse(
            "review implementation is not an exact commit identity",
        ));
    }
    let (settle_id, _, _) = review_steps(landing);
    let Some(output) = state
        .pipeline
        .get(settle_id)
        .filter(|value| !value.is_null())
    else {
        return Ok(None);
    };
    let settle = checkpoint(settle_id, "review_gate_settle")?;
    if output["gate"] == "not_required" && output["reviewer_fixed"] == false {
        return Ok(None);
    }
    if settle["gate"] != "passed"
        || field(settle, "implementation_head_sha")? != implementation
        || field(settle, "reviewed_base_sha")? != base
    {
        return Err(refuse(
            "review settlement does not bind its implementation and base",
        ));
    }
    let reviewed = field(settle, "reviewed_head_sha")?;
    if settle["reviewer_fixed"] == false && reviewed == implementation {
        return Ok(None);
    }
    if settle["reviewer_fixed"] != true
        || reviewed == implementation
        || !observation::is_exact_sha(reviewed)
        || !observation::is_git_ancestor(repo, implementation, reviewed)?
    {
        return Err(refuse(
            "reviewer head is not an authenticated advancing correction",
        ));
    }
    Ok(Some(reviewed))
}

/// The definition revalidates a settled correction against its
/// implementation before publishing it, in that order.
fn correction_definition(job: &JobV2, landing: bool) -> Result<(), OrbitError> {
    let (settle_id, validate_id, publication_id) = review_steps(landing);
    require_input(
        job,
        validate_id,
        "ownership_base_sha",
        &format!("{{{{ steps.{settle_id}.output.implementation_head_sha }}}}"),
    )?;
    let position = |id: &str| job.steps.iter().position(|step| step.id == id);
    let predecessor = if landing { "pr_open" } else { "sync_base" };
    let (Some(before), Some(settle), Some(validate), Some(push)) = (
        position(predecessor),
        position(settle_id),
        position(validate_id),
        position(publication_id),
    ) else {
        return Err(refuse("review publication definition is incomplete"));
    };
    if !(before < settle && settle < validate && validate < push) {
        return Err(refuse("review publication steps are out of order"));
    }
    Ok(())
}

/// A host settlement authorizes an advancing reviewer head only after the host
/// validated that exact head and attributed its changes to the implementation.
///
/// [ORB-35393] A workspace that requires no command validates nothing: its
/// revalidation records `skipped_no_required_commands`, which is accepted
/// only through [`unvalidated_correction`].
pub(super) fn reviewed_head<'a>(
    job: &JobV2,
    state: &'a PipelineState,
    checkpoint: &impl Fn(&str, &str) -> Result<&'a Value, OrbitError>,
    landing: bool,
    implementation: &'a str,
    binding: ReviewBinding<'_>,
    repo: &std::path::Path,
) -> Result<&'a str, OrbitError> {
    let ReviewBinding { branch, base, .. } = binding;
    let (_, validate_id, _) = review_steps(landing);
    let Some(reviewed) =
        settled_correction(state, checkpoint, landing, implementation, base, repo)?
    else {
        return Ok(implementation);
    };
    let next = "after resolving the evidence, run `orbit task settle-merged <task-id>`";
    let validation = checkpoint(validate_id, "candidate_validate").map_err(|error| {
        refuse(format!(
            "reviewer validation evidence for expected published head {reviewed} could not be authenticated ({error}); {next}"
        ))
    })?;
    let decision = validation.get("decision").and_then(Value::as_str);
    if validation.get("phase").and_then(Value::as_str) == Some("validate")
        && decision == Some(SKIPPED_NO_REQUIRED_COMMANDS)
    {
        unvalidated_correction(validation, binding, (implementation, reviewed), repo)
            .map_err(|what| {
                refuse(format!(
                    "reviewer validation ran no command and {what}; expected published head {reviewed}; {next}"
                ))
            })?;
        correction_definition(job, landing)?;
        return Ok(reviewed);
    }
    let tested = validation.get("tested_head").and_then(Value::as_str);
    let tested_description = match tested {
        Some(head) if observation::is_exact_sha(head) => head,
        _ => "missing or invalid tested_head",
    };
    if validation.get("phase").and_then(Value::as_str) != Some("validate")
        || !matches!(
            decision,
            Some("passed" | "passed_with_known_red" | "passed_with_flaky_tests")
        )
        || tested != Some(reviewed)
        || validation.get("branch").and_then(Value::as_str) != Some(branch)
    {
        return Err(refuse(format!(
            "reviewer validation does not bind the published head: reviewed head {tested_description}, expected published head {reviewed}; {validate_id} must record a passing validation on the publication branch; {next}"
        )));
    }
    correction_definition(job, landing)?;
    Ok(reviewed)
}

/// The paths `descendant` changes from `ancestor`, without rename detection,
/// as `git diff --name-only --no-renames` names them. Read by object id, so no
/// worktree, index or replacement ref takes part.
fn changed_paths(
    repo: &std::path::Path,
    ancestor: &str,
    descendant: &str,
) -> Result<BTreeSet<String>, git2::Error> {
    let repo = git2::Repository::open(repo)?;
    let tree = |sha: &str| {
        git2::Oid::from_str(sha)
            .and_then(|oid| repo.find_commit(oid))
            .and_then(|commit| commit.tree())
    };
    let diff = repo.diff_tree_to_tree(Some(&tree(ancestor)?), Some(&tree(descendant)?), None)?;
    Ok(diff
        .deltas()
        .filter_map(|delta| delta.new_file().path().or(delta.old_file().path()))
        .map(|path| path.to_string_lossy().into_owned())
        .collect())
}

/// [ORB-35393] Accept a reviewer revalidation that ran no command only where
/// none was owed and the host's own records bind it to the settled correction:
///
/// - the workspace's current required validation is empty, and the checkpoint
///   ran and referenced no command, so no pass is claimed;
/// - its `owned_paths`, the attribution the host made from the settled
///   implementation to the head it observed, are exactly the paths
///   `implementation..reviewed` changes in this repository;
/// - a recorded `tested_head`, `branch` and `base_sha` name the reviewed head,
///   the publication branch and the synchronized base, and a recorded head
///   names its branch.
///
/// Output from before the skip recorded its head (the historical shape)
/// carries neither `tested_head` nor `branch`. Its head and branch identities
/// rest on the settlement, which this caller has authenticated, and on the
/// publication checkpoint and pull request, which the caller binds next.
/// Returns what disagrees.
fn unvalidated_correction(
    validation: &Value,
    binding: ReviewBinding<'_>,
    (implementation, reviewed): (&str, &str),
    repo: &std::path::Path,
) -> Result<(), String> {
    if binding.owes_validation {
        return Err(
            "the workspace now requires validation commands, which never ran on this head"
                .to_string(),
        );
    }
    if validation.get("commands") != Some(&json!([]))
        || validation.get("validation") != Some(&json!([]))
    {
        return Err("its command record is not empty".to_string());
    }
    let recorded = |key: &str| validation.get(key).filter(|value| !value.is_null());
    match (recorded("tested_head"), recorded("branch")) {
        (None, None) => {}
        (Some(head), Some(branch)) => {
            if head.as_str() != Some(reviewed) || branch.as_str() != Some(binding.branch) {
                return Err(
                    "its observed head or branch is not the reviewed publication".to_string(),
                );
            }
        }
        _ => return Err("it records a head without its branch".to_string()),
    }
    if recorded("base_sha").is_some_and(|base| base.as_str() != Some(binding.base)) {
        return Err("its base is not the synchronized base".to_string());
    }
    let owned = validation
        .get("owned_paths")
        .and_then(Value::as_array)
        .map(|paths| {
            paths
                .iter()
                .map(|path| path.as_str().map(str::to_string))
                .collect::<Option<BTreeSet<_>>>()
        })
        .ok_or_else(|| "it records no reviewer path attribution".to_string())?
        .ok_or_else(|| "its reviewer path attribution is malformed".to_string())?;
    let changed = changed_paths(repo, implementation, reviewed)
        .map_err(|error| format!("the correction's changed paths are unreadable ({error})"))?;
    if changed.is_empty() || owned != changed {
        return Err(
            "its reviewer path attribution is not the settled correction's change".to_string(),
        );
    }
    Ok(())
}

fn require_input(job: &JobV2, id: &str, key: &str, expected: &str) -> Result<(), OrbitError> {
    let input = job
        .steps
        .iter()
        .find(|step| step.id == id)
        .and_then(|step| match &step.body {
            JobV2StepBody::Target(target) => target.default_input.as_ref(),
            _ => None,
        });
    if input
        .and_then(|input| input.get(key))
        .and_then(Value::as_str)
        != Some(expected)
    {
        return Err(refuse(format!(
            "{id} does not bind {key} to its authenticated predecessor"
        )));
    }
    Ok(())
}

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

pub(super) fn published_head<'a>(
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
pub(super) fn incomplete_review_pushed_head<'a>(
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
pub(super) fn preserved_landing_review_head(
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
pub(super) fn unpublished_completion_repair_tip(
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
pub(super) fn recorded_unpublished_completion_head(state: &PipelineState) -> Option<String> {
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
