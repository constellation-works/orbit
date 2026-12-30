use super::*;

/// The publication a settled reviewer correction must bind, and whether the
/// workspace's required validation names any command it would owe.
#[derive(Clone, Copy, Debug)]
pub(in crate::app::run::resume::source_repair) struct ReviewBinding<'b> {
    pub(in crate::app::run::resume::source_repair) branch: &'b str,
    pub(in crate::app::run::resume::source_repair) base: &'b str,
    pub(in crate::app::run::resume::source_repair) owes_validation: bool,
    history: &'b [TaskHistoryEntry],
}

impl<'b> ReviewBinding<'b> {
    /// Bind `branch` and `base` under `required`, the validation commands this
    /// host's reviewer revalidation would run now.
    pub(in crate::app::run::resume::source_repair) fn new(
        branch: &'b str,
        base: &'b str,
        required: &[String],
        history: &'b [TaskHistoryEntry],
    ) -> Self {
        Self {
            branch,
            base,
            owes_validation: !required.is_empty(),
            history,
        }
    }
}

/// Preserved non-accept before-landing reviewer commit `R` on a durable
/// candidate ref (`refs/orbit/candidates/<task>/<run>`), leaving `origin`
/// PR branch and PR head at `published`.
#[derive(Clone, Debug)]
pub(in crate::app::run::resume::source_repair) struct PreservedReviewTip {
    pub(in crate::app::run::resume::source_repair) head: String,
    pub(in crate::app::run::resume::source_repair) durable_ref: String,
}

/// An unpublished local repair commit recorded by `complete_pr` for re-review
/// (`re_review_required: true`) when `re_push` has not published it yet.
#[derive(Clone, Debug)]
pub(in crate::app::run::resume::source_repair) struct CompletionRepairTip {
    pub(in crate::app::run::resume::source_repair) head: String,
    /// Commit `head` must descend from: the published head when
    /// `rewritten == false` (a fast-forward check repair), or `rebased.base_sha`
    /// when `rewritten == true` (a conflict/base rebase).
    pub(in crate::app::run::resume::source_repair) ancestor: String,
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
pub(super) fn settled_correction<'a>(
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
pub(super) fn correction_definition(job: &JobV2, landing: bool) -> Result<(), OrbitError> {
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
pub(in crate::app::run::resume::source_repair) fn reviewed_head<'a>(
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
        && matches!(
            decision,
            Some(SKIPPED_NO_REQUIRED_COMMANDS | "skipped_light_delivery")
        )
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
/// - the host recorded a light-delivery skip for this correction or the
///   workspace's current required validation is empty, and the checkpoint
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
    if validation["decision"] == "skipped_light_delivery" {
        use orbit_types::task::{
            LIGHT_DELIVERY_APPLIED_EVENT, RecordedLightDeliveryDecision, SKIP_VALIDATION_TAG,
        };

        // The history note abbreviates the commit. Require the host checkpoint
        // to bind its full id, branch and base in addition to that same note.
        let applied = binding.history.iter().any(|entry| {
            entry.by == "system"
                && entry.event == LIGHT_DELIVERY_APPLIED_EVENT
                && entry.note.as_deref() == validation["note"].as_str()
                && RecordedLightDeliveryDecision::decode(entry).is_some_and(|decision| {
                    let key = decision.replay_key();
                    key.tag() == SKIP_VALIDATION_TAG && Some(key.candidate()) == reviewed.get(..12)
                })
        });
        if !applied
            || validation["tested_head"] != reviewed
            || validation["branch"] != binding.branch
            || validation["base_sha"] != binding.base
        {
            return Err(
                "no matching host light-delivery decision covers this head, branch and base".into(),
            );
        }
    } else if binding.owes_validation {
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

pub(super) fn require_input(
    job: &JobV2,
    id: &str,
    key: &str,
    expected: &str,
) -> Result<(), OrbitError> {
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
