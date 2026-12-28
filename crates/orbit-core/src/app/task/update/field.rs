use orbit_common::OrbitError;
use orbit_common::security::redaction::redact_all;
use orbit_types::task::{
    CrewSource, GRANTED_TOOLS_FIELD, LIGHT_DELIVERY_TAGS, REQUIRES_LABELS_FIELD,
    SECURITY_STATE_REVIEW_TAG, Task, TaskStatus, is_system_identity_tag, is_valid_orb_task_id,
    normalize_host_labels, normalize_required_tools, normalize_task_dependencies,
    normalize_task_tags, requires_security_state_review, validate_os_tags,
    validate_task_dependencies_with,
};
use orbit_types::workflow::normalize_instruction_tag;

use super::artifacts::validate_pr_status;
use super::entry::{TaskFieldWriter, ValidatedTaskFieldEdits};
use crate::app::port::TaskJob;
use crate::app::port::TaskResident;
use crate::app::task;
use crate::app::task::ContextCreationAuthorization;
use crate::app::task::CreationCrewAssignment;
use crate::app::task::pilot::{
    STABLE_TIER_BREAKING_TAG, StableTierBreakingHold, configured_hold_tag,
    refuse_unauthorized_pilot_skip, stable_tier_breaking_hold,
};
use crate::app::task::refuse_unauthorized_readiness_waiver;
use crate::app::task::{
    TaskCrewPoolPort, TaskResidentPort, TaskUpdateParams, canonicalize_context_files_for_read,
    context_workspace_root, normalize_context_files_for_write,
};
use crate::runtime::Host;
use crate::runtime::Run;
use crate::runtime::Stored;
use crate::unit::host_label::refuse_unservable_labels;

/// Re-check, under the task lock, the creation intent an operator
/// surface's screening derived before the write: every newly authorized
/// selector is part of the written scope, and a grant the screening
/// relied on is still the task's grant. A concurrent write that revoked
/// or replaced it makes this write fail instead of storing a missing
/// target with no authorization behind it.
pub(super) fn ensure_context_creation_current(
    rt: &Stored,
    task: &Task,
    creation: &ContextCreationAuthorization,
    context_files: &[String],
) -> Result<(), OrbitError> {
    if let Some(outside) = creation
        .authorize
        .iter()
        .find(|selector| !context_files.contains(selector))
    {
        return Err(OrbitError::InvalidInput(format!(
            "creation authorization for `{outside}` does not match a selector this write stores"
        )));
    }
    if let Some(relied_on) = &creation.relied_on
        && task::context_creation_state(rt, task)?.identity().as_ref() != Some(relied_on)
    {
        return Err(OrbitError::InvalidInput(format!(
            "task '{}' context creation authorization changed during this write; \
                 re-read the task and retry",
            task.id
        )));
    }
    Ok(())
}

/// Apply the validation and canonicalization shared by ordinary updates
/// and the guarded start body before either path reaches the record layer.
///
/// `writer` is this caller's trusted class. Light-delivery tag additions
/// consult it, not the process environment alone [ORB-16872].
pub(crate) fn validate_and_normalize_task_field_edits(
    rt: &Run,
    id: &str,
    task: &Task,
    mut params: TaskUpdateParams,
    writer: TaskFieldWriter,
) -> Result<ValidatedTaskFieldEdits, OrbitError> {
    // Both ordinary updates and guarded starts reach this application
    // boundary, including CLI/dashboard callers that bypass tool-host
    // sanitization. Scrub prose before it enters a bundle or write journal.
    if let Some(comment) = &params.comment {
        TaskResident(rt).refuse_resident_comment_needing_redaction(comment)?;
    }
    for value in [
        &mut params.title,
        &mut params.description,
        &mut params.plan,
        &mut params.execution_summary,
        &mut params.comment,
    ]
    .into_iter()
    .flatten()
    {
        *value = redact_all(value);
    }
    if let Some(criteria) = &mut params.acceptance_criteria {
        for criterion in criteria {
            *criterion = redact_all(criterion);
        }
    }
    if let Some(Some(value)) = &params.pr_status {
        params.pr_status = Some(validate_pr_status(value)?);
    }
    let context_root = context_workspace_root(&rt.base().paths().repo_root, None);
    if let Some(candidates) = params.context_files.take() {
        let candidates = normalize_context_files_for_write(candidates, &context_root)?;
        ensure_context_creation_current(rt.stored(), task, &params.context_creation, &candidates)?;
        params.context_files = Some(candidates);
    } else {
        // Creation intent describes a replacement scope; without one there
        // is nothing it could authorize.
        params.context_creation = Default::default();
        // An unrelated edit re-canonicalizes what is already stored and
        // writes the result back only when every declaration survived and
        // the canonical form differs. It never drops one: a selector whose
        // target does not exist is scope the task still owns, and losing
        // it here would silently shrink the footprint its locks protect.
        // A selector that cannot be canonicalized at all is left stored
        // verbatim for `orbit task lint` to report [ORB-12490].
        let canonical = canonicalize_context_files_for_read(&task.context_files, &context_root);
        if canonical.len() == task.context_files.len() && canonical != task.context_files {
            params.context_files = Some(canonical);
        }
    }
    if let Some(dependencies) = params.dependencies.take() {
        let normalized_dependencies = normalize_task_dependencies(dependencies)?;
        validate_task_dependencies_with(Some(id), &normalized_dependencies, |dep_id| {
            if !is_valid_orb_task_id(dep_id) {
                return Ok::<_, OrbitError>(None);
            }
            Ok(rt
                .stored()
                .stores()
                .tasks()
                .get_task(dep_id)?
                .map(|task| task.dependencies()))
        })?;
        params.dependencies = Some(normalized_dependencies);
    }
    if let Some(hold) = &mut params.hold {
        if let orbit_types::task::TaskHoldInput::Set(text) = hold {
            text.validate()?;
            text.reason = orbit_common::security::redaction::redact_all(&text.reason);
            text.until = orbit_common::security::redaction::redact_all(&text.until);
        }
        params.tags = hold.resolve_tags(params.tags.take(), &task.tags)?;
    }
    if let Some(tags) = params.tags.take() {
        let tags = normalize_task_tags(tags);
        validate_os_tags(&tags)?;
        if !params.allow_drop_system_tags {
            for existing in &task.tags {
                if is_system_identity_tag(existing) {
                    let normalized_existing = existing.trim().to_ascii_lowercase();
                    if !tags.iter().any(|t| t == &normalized_existing) {
                        return Err(OrbitError::SystemIdentityTagDropped {
                            tag: existing.clone(),
                        });
                    }
                }
            }
        }
        // [ORB-16855] [ORB-16872] A light-delivery tag skips review or
        // validation, so only filing or an operator may add it. An
        // attributed agent or tool writer is refused even when this
        // process has no agent envelope — the normal shape of a
        // user-launched MCP server — and so is a caller that names nobody
        // and is not a proven operator. Removing a tag stays allowed.
        let mapped_review_skip = rt
            .base()
            .review_skip_settings()
            .tags()
            .map(str::to_string)
            .collect::<Vec<_>>();
        if writer == TaskFieldWriter::Agent
            && let Some(added) = LIGHT_DELIVERY_TAGS
                .iter()
                .map(|tag| (*tag).to_string())
                .chain(mapped_review_skip)
                .find(|tag| {
                    tags.iter().any(|new| new == tag) && !task.tags.iter().any(|old| old == tag)
                })
        {
            return Err(OrbitError::CapabilityDenied(format!(
                "only an operator can add `{added}` to an existing task; filing the task can \
                 set it too"
            )));
        }
        if writer == TaskFieldWriter::Agent
            && requires_security_state_review(&task.tags)
            && !requires_security_state_review(&tags)
        {
            return Err(OrbitError::CapabilityDenied(format!(
                "only an operator can remove `{SECURITY_STATE_REVIEW_TAG}` from a task"
            )));
        }
        // [ORB-21238] `no-pilot` on an assessed or preparing task
        // bypasses the pilot gate: an operator decision.
        refuse_unauthorized_pilot_skip(rt, task, &tags, writer)?;
        // [ORB-25084] The readiness waiver lifts admission gates: an
        // operator act. Removing it stays open to every writer.
        refuse_unauthorized_readiness_waiver(task, &tags, writer)?;
        // A tag that holds a task for a person is that hold, so only an
        // operator may take it off.
        refuse_unauthorized_hold_tag_removal(rt, task, &tags, writer)?;
        params.tags = Some(tags);
    }
    if let Some(target) = params.status {
        refuse_unauthorized_stable_tier_breaking_release(rt.host(), task, target, writer)?;
    }
    // [granted-tools §1] An unchanged grant is no change, so it needs no
    // window and writes no history. A changed one names tools exactly as
    // a requirement does and is admitted only before dispatch.
    let mut granted_tools_change = None;
    if let Some(granted) = params.granted_tools.take() {
        let granted = normalize_required_tools(granted);
        task::validate_granted_tools(rt, &granted)?;
        if granted != task.granted_tools {
            task::refuse_run_bound_tool_names(rt.host(), GRANTED_TOOLS_FIELD, &granted)?;
            let state =
                super::grant_window::admit_granted_tools_change(rt.stored(), task, params.status)?;
            granted_tools_change = Some((task.granted_tools.clone(), state));
            params.granted_tools = Some(granted);
        }
    }
    // A replacement label requirement must be one some registered
    // serving host carries, together with the tags this write leaves. A
    // tags edit re-checks the stored requirement too, so retagging a
    // labelled task cannot strand it [ORB-18347].
    if let Some(labels) = params.requires_labels.take() {
        params.requires_labels = Some(normalize_host_labels(labels, REQUIRES_LABELS_FIELD)?);
    }
    let tags_changed = params
        .tags
        .as_deref()
        .is_some_and(|tags| tags != task.tags.as_slice());
    if tags_changed || params.requires_labels.is_some() {
        refuse_unservable_labels(
            rt.stored(),
            params.tags.as_deref().unwrap_or(&task.tags),
            params
                .requires_labels
                .as_deref()
                .unwrap_or(&task.requires_labels),
        )?;
    }
    // [ORB-12717] Clearing the crew is "no crew supplied", so the pools
    // decide again for the complexity this write leaves the task with —
    // a re-queue after a provider failure lands on a fresh draw instead of
    // on nothing. A pool assignment from another tier or a default fallback
    // is redrawn when complexity changes too.
    let mut crew_assignment = None;
    let mut crew_redraw_history = None;
    if let Some(crew) = &mut params.crew {
        *crew = rt.host().canonical_task_crew_name(crew.as_deref())?;
        if crew.is_none() {
            crew_assignment = TaskJob(rt).creation_crew(
                params.complexity.or(task.complexity),
                None,
                params.tags.as_deref().unwrap_or(&task.tags),
                params
                    .requires_labels
                    .as_deref()
                    .unwrap_or(&task.requires_labels),
                params
                    .context_files
                    .as_deref()
                    .unwrap_or(&task.context_files),
                &mut || TaskJob(rt).random_crew_draw_ticket(),
            )?;
            *crew = crew_assignment
                .as_ref()
                .map(|assignment| assignment.crew.clone());
        } else {
            // An explicit update must not pin a disabled crew onto a task.
            // A human crew is no agent: it is assigned, never dispatched.
            if !rt.host().is_human_crew(crew.as_deref()) {
                rt.host().resolve_crew_for_task(None, crew.as_deref())?;
            }
            crew_assignment = crew.as_ref().map(|crew| CreationCrewAssignment {
                crew: crew.clone(),
                source: CrewSource::Explicit,
            });
        }
    }
    let mut crew_source = params.crew.as_ref().map(|_| {
        crew_assignment
            .as_ref()
            .map(|assignment| assignment.source.clone())
    });
    // A tag or context-file edit can move the task to another type pool
    // (`workflow.type_complexity_crews`), which redraws it like a re-rate.
    let reclassified = params.tags.as_ref().is_some_and(|tags| *tags != task.tags)
        || params
            .context_files
            .as_ref()
            .is_some_and(|context_files| *context_files != task.context_files);
    let rerated_complexity = params
        .complexity
        .filter(|complexity| Some(*complexity) != task.complexity);
    if params.crew.is_none() && (rerated_complexity.is_some() || reclassified) {
        let complexity = rerated_complexity.or(task.complexity);
        let mut rerated = task.clone();
        if let Some(tags) = &params.tags {
            rerated.tags.clone_from(tags);
        }
        if let Some(labels) = &params.requires_labels {
            rerated.requires_labels.clone_from(labels);
        }
        if let Some(context_files) = &params.context_files {
            rerated.context_files.clone_from(context_files);
        }
        crew_redraw_history = TaskJob(rt).rerated_crew(&mut rerated, complexity)?;
        if crew_redraw_history.is_some() {
            params.crew = Some(rerated.crew);
            crew_source = Some(rerated.crew_source);
        }
    }
    if let Some(orchestrator) = &mut params.orchestrator {
        *orchestrator = rt.host().canonical_crew_name(orchestrator.as_deref())?;
        if !matches!(task.status, TaskStatus::Proposed | TaskStatus::Backlog) {
            return Err(OrbitError::InvalidInput(format!(
                "task {id} is {}; orchestrator can only be changed while proposed or backlog",
                task.status
            )));
        }
    }
    if params.crew.is_some() || params.tags.is_some() {
        let tags = params.tags.as_deref().unwrap_or(&task.tags);
        let crew = match &params.crew {
            Some(crew) => crew.clone(),
            None => task.crew.clone(),
        };
        if let Some(crew) = crew.as_deref()
            && !rt.host().is_human_crew(Some(crew))
        {
            task::refuse_unsatisfiable_os_crew(rt.host(), tags, crew)?;
        }
    }
    if params.status == Some(TaskStatus::Done) && task.status != TaskStatus::Done {
        let mut preview = task.clone();
        if let Some(relations) = &params.relations {
            preview.relations = relations.clone();
        }
        task::ensure_resolves_are_workspace_local(rt.stored(), &preview)?;
    }

    Ok(ValidatedTaskFieldEdits {
        params,
        crew_assignment,
        crew_source,
        crew_redraw_history,
        granted_tools_change,
    })
}

/// Refuse a writer other than an operator whose normalized `tags` would take
/// a holding tag off `task`: `stable-tier-breaking` while its hold stands, or
/// stood when the proposal was rejected, and a `workflow.approval_hold_tags`
/// tag on a proposal. Adding such a tag stays open: it only holds more.
fn refuse_unauthorized_hold_tag_removal(
    rt: &Run,
    task: &Task,
    tags: &[String],
    writer: TaskFieldWriter,
) -> Result<(), OrbitError> {
    if writer == TaskFieldWriter::Operator {
        return Ok(());
    }
    let removed = task
        .tags
        .iter()
        .filter(|old| normalize_instruction_tag(old).is_some_and(|old| !tags.contains(&old)))
        .cloned()
        .collect::<Vec<_>>();
    if removed.iter().any(|tag| tag == STABLE_TIER_BREAKING_TAG)
        && let Some(hold) = unreleased_stable_tier_breaking_hold(rt.host(), task)?
    {
        return Err(OrbitError::CapabilityDenied(format!(
            "only an operator can remove `{STABLE_TIER_BREAKING_TAG}` from held task {}: \
             removing the tag releases the stable-tier breaking hold ({}) without sign-off. \
             Ask an operator to remove the tag or record a sign-off (`task-pilot-admission: clear` \
             or `approve-anyway` with evidence)",
            task.id, hold.guide_file
        )));
    }
    if task.status == TaskStatus::Proposed
        && let Some(tag) = configured_hold_tag(rt.base().approval_hold_tags(), &removed)
    {
        return Err(OrbitError::CapabilityDenied(format!(
            "only an operator can remove `{tag}` from proposed task {}: the tag holds it for a \
             person (`workflow.approval_hold_tags`). Ask a person to remove the tag or to \
             approve the task",
            task.id
        )));
    }
    Ok(())
}

/// Refuse a writer other than an operator that moves a held proposal toward
/// work: a move out of `proposed` ends the hold without sign-off. Rejecting and
/// archiving stay open. Every update, start and approval passes this check.
pub(crate) fn refuse_unauthorized_stable_tier_breaking_release(
    rt: &Host,
    task: &Task,
    target: TaskStatus,
    writer: TaskFieldWriter,
) -> Result<(), OrbitError> {
    if writer == TaskFieldWriter::Operator
        || target == task.status
        || !matches!(
            target,
            TaskStatus::Backlog
                | TaskStatus::InProgress
                | TaskStatus::Someday
                | TaskStatus::Blocked
        )
    {
        return Ok(());
    }
    let Some(hold) = unreleased_stable_tier_breaking_hold(rt, task)? else {
        return Ok(());
    };
    Err(OrbitError::CapabilityDenied(format!(
        "only an operator can move held task {} to {target}: the stable-tier breaking hold \
         ({}) has no sign-off. Ask an operator to make this move or to release the hold",
        task.id, hold.guide_file
    )))
}

/// The stable-tier breaking hold on `task` that only an operator may lift: the
/// one on a proposal, or the one a proposal still carried when it was rejected,
/// since reopening a rejected task would otherwise skip it.
fn unreleased_stable_tier_breaking_hold(
    rt: &Host,
    task: &Task,
) -> Result<Option<StableTierBreakingHold>, OrbitError> {
    let history = || task::get_task_history(rt.stored(), &task.id);
    if task.status != TaskStatus::Rejected
        || !task.tags.iter().any(|tag| tag == STABLE_TIER_BREAKING_TAG)
    {
        return stable_tier_breaking_hold(rt, task, &history);
    }
    let rejected_as_proposal = history()?
        .iter()
        .rev()
        .find(|entry| entry.to_status == Some(TaskStatus::Rejected))
        .is_some_and(|entry| entry.from_status == Some(TaskStatus::Proposed));
    if !rejected_as_proposal {
        return Ok(None);
    }
    let mut proposal = task.clone();
    proposal.status = TaskStatus::Proposed;
    stable_tier_breaking_hold(rt, &proposal, &history)
}
