//! Task crew assignment and durable assignment provenance.

use orbit_common::OrbitError;
use orbit_types::task::{
    CREW_REDRAWN_EVENT, CrewAssignmentState, CrewSource, RecordedCrewAssignment, Task,
    TaskComplexity, TaskDecision, TaskHistoryEntry, TaskOsRequirement,
};
use serde_json::Value;

use super::pool::{capture_auto_crew_pools, complexity_pool_candidates};
use crate::app::task;
use crate::app::task::{CreationCrewAssignment, CrewCandidate};
use crate::runtime::Host;
use crate::runtime::Run;
use crate::runtime::Stored;
use crate::runtime::run_input::non_empty;
use crate::unit::crew_pool::admission::task_crew_has_admitted_delivery;
use crate::unit::crew_pool::auto_effort::creation_auto_effort_subject;
use crate::unit::crew_pool::auto_effort::reresolve_auto_candidates;
use crate::unit::crew_pool::draw::{
    permitted_candidates, random_crew_ticket, weighted_candidates, weighted_draw,
};
use crate::unit::crew_pool::pool::PoolHost;
use crate::unit::crew_pool::purpose::purpose_pool_candidates;
use crate::unit::crew_pool::purpose::task_crew_purpose;
use crate::unit::crew_pool::task_type::{task_type_pool_route, type_pool_candidates};
use crate::unit::host_label::{effective_task_host_labels, label_carrier_oses};

/// Recover legacy assignment provenance only from the latest assignment
/// that names the current crew. Missing evidence preserves an explicit pin.
pub(crate) fn task_crew_source(rt: &Stored, task: &Task) -> Result<Option<CrewSource>, OrbitError> {
    if task.crew_source.is_some() {
        return Ok(task.crew_source.clone());
    }
    let Some(crew) = task.crew.as_deref() else {
        return Ok(None);
    };
    let history = task::get_task_history(rt, &task.id)?;
    let Some(assignment) = history
        .iter()
        .rev()
        .find_map(RecordedCrewAssignment::from_entry)
    else {
        return Ok(None);
    };
    Ok((assignment.known_after_crew() == Some(crew))
        .then(|| assignment.known_after_source().cloned())
        .flatten())
}

/// Redraw a pool assignment from another tier or a default fallback before
/// publishing the new complexity, or a pool or default assignment whose
/// edited tags or context files route it to another type pool. `task`
/// already carries the edited tags and context files; `complexity` is
/// the tier the write leaves it at. The caller commits crew, source and
/// this history together under the task write lock. Active or reserved
/// deliveries keep their admitted crew and source; a later fresh admission
/// evaluates the edited classification independently.
pub(crate) fn rerate_task_crew(
    runtime: &Run,
    task: &mut Task,
    complexity: Option<TaskComplexity>,
) -> Result<Option<TaskHistoryEntry>, OrbitError> {
    let rt = runtime.host();
    // A task assigned to a human crew keeps it: no re-rate draws it onto
    // an agent.
    if rt.is_human_crew(task.crew.as_deref()) {
        return Ok(None);
    }
    let Some(source) = task_crew_source(rt.stored(), task)? else {
        return Ok(None);
    };
    let assigned_tier = source
        .pool_tier()
        .or_else(|| source.type_route().map(|(_, tier)| tier));
    if source != CrewSource::Default && assigned_tier.is_none() {
        return Ok(None);
    }
    let complexity_changed = complexity != task.complexity;
    let route = task_type_pool_route(rt, complexity, &task.tags, &task.context_files);
    let target = route.as_ref().map_or_else(
        || complexity.map(CrewSource::Pool),
        |route| Some(route.crew_source()),
    );
    let unchanged = if source == CrewSource::Default {
        !complexity_changed && route.is_none()
    } else {
        target.as_ref() == Some(&source)
    };
    let tier_change = complexity_changed && complexity.is_some_and(|tier| tier.is_assessed());
    if unchanged || task_crew_has_admitted_delivery(runtime, task, tier_change)? {
        return Ok(None);
    }
    let before = CrewAssignmentState::new(task.crew.clone(), Some(source.clone()));
    let assignment = creation_crew_assignment(
        rt,
        complexity,
        None,
        &task.tags,
        &task.requires_labels,
        &task.context_files,
        &mut random_crew_ticket,
    )?;
    // A type pool none of whose members can run here leaves the task on
    // its pool; a tag edit alone does not re-roll that draw.
    if !complexity_changed
        && assignment.as_ref().map(|assignment| &assignment.source) == Some(&source)
    {
        return Ok(None);
    }
    task.crew = assignment
        .as_ref()
        .map(|assignment| assignment.crew.clone());
    task.crew_source = assignment.map(|assignment| assignment.source);
    let reason = if complexity_changed {
        format!(
            "complexity changed to {}",
            complexity.map_or("unassessed", TaskComplexity::as_str)
        )
    } else {
        match &route {
            Some(route) => format!("the task was reclassified as type {}", route.task_type),
            None => "the task no longer classifies to a type pool".to_string(),
        }
    };
    Ok(Some(
        TaskHistoryEntry::new(chrono::Utc::now(), "system", CREW_REDRAWN_EVENT)
            .with_note(Some(format!(
                "crew redrawn from {} (`{}`) to {} (`{}`) after {reason}",
                source,
                before.crew.as_deref().unwrap_or("(none)"),
                task.crew_source
                    .as_ref()
                    .map_or("unassigned".to_string(), ToString::to_string),
                task.crew.as_deref().unwrap_or("(none)"),
            )))
            .with_decision(Some(TaskDecision::CrewAssignment(
                RecordedCrewAssignment::new(
                    before,
                    CrewAssignmentState::new(task.crew.clone(), task.crew_source.clone()),
                ),
            ))),
    ))
}

/// Decide the crew a task is created with [ORB-12717].
///
/// An explicit crew wins; then the pool of the purpose the task's tags
/// name, when one is configured (source `purpose:<purpose>`); then the
/// pool `workflow.type_complexity_crews` gives the task's type at its
/// complexity (source `type:<type>/<tier>`).
/// Creation and complexity re-rates draw from the complexity pools;
/// a status transition alone never revisits the choice, and
/// `task update --crew ""` re-enters here for the task's current
/// complexity. Complexity pools exclude crews incompatible with the tags
/// this write leaves the task with, before drawing. An explicit crew is
/// kept exactly as the caller wrote it.
/// [ORB-17770] Under usage pressure, both pool draws weigh their members
/// by crew pressure; this covers task add, `task update --crew ""` and
/// [`rerate_task_crew`]. The recorded source stays the pool's.
/// Pool draws skip this host's live provider limits before image filtering
/// and weighting. A wholly limited pool leaves the crew unset for admission
/// to retry, without falling through to another pool or the default.
/// `None` also means this workspace can name no crew at all.
pub(crate) fn creation_crew_assignment(
    rt: &Host,
    complexity: Option<TaskComplexity>,
    explicit: Option<&str>,
    tags: &[String],
    requires_labels: &[String],
    context_files: &[String],
    random: &mut impl FnMut() -> Result<u64, OrbitError>,
) -> Result<Option<CreationCrewAssignment>, OrbitError> {
    if let Some(explicit) = explicit.and_then(non_empty) {
        return Ok(Some(CreationCrewAssignment {
            crew: explicit.to_string(),
            source: CrewSource::Explicit,
        }));
    }
    // A `<crew>@auto` member resolves from the tier and footprint this
    // write leaves the task with; admission resolves it again.
    let subject = creation_auto_effort_subject(complexity, context_files);
    if let Some(purpose) = task_crew_purpose(tags)
        && let Some((candidates, _)) = purpose_pool_candidates(rt, purpose, false)?
    {
        let source = CrewSource::Purpose(purpose.as_str().to_string());
        let draw_source = source.to_string();
        let candidates = reresolve_auto_candidates(rt, candidates, &subject)?;
        let Some(candidates) = creation_pool_filtered(rt, candidates) else {
            return Ok(None);
        };
        let candidates = creation_weighted(rt, candidates);
        let candidates = permitted_candidates(candidates, &draw_source, None)?;
        let selected = weighted_draw(&candidates, &draw_source, random)?;
        return Ok(Some(CreationCrewAssignment {
            crew: selected.crew.name.clone(),
            source,
        }));
    }
    let required = effective_task_host_labels(rt.base(), tags, requires_labels);
    let task_os = label_narrowed_os(rt.stored(), TaskOsRequirement::from_tags(tags), &required);
    if let Some(route) = task_type_pool_route(rt, complexity, tags, context_files)
        && let Some((candidates, _)) =
            type_pool_candidates(rt, &route, PoolHost::Serving(&task_os))?
    {
        let source = route.crew_source();
        let draw_source = source.to_string();
        let candidates = reresolve_auto_candidates(rt, candidates, &subject)?;
        let Some(candidates) = creation_pool_filtered(rt, candidates) else {
            return Ok(None);
        };
        let candidates = creation_weighted(rt, candidates);
        let candidates = permitted_candidates(candidates, &draw_source, None)?;
        let selected = weighted_draw(&candidates, &draw_source, random)?;
        return Ok(Some(CreationCrewAssignment {
            crew: selected.crew.name.clone(),
            source,
        }));
    }
    let pools = capture_auto_crew_pools(rt, &Value::Null)?;
    if let Some(complexity) = complexity
        && let Some((candidates, _)) =
            complexity_pool_candidates(rt, Some(complexity), &pools, PoolHost::Serving(&task_os))?
    {
        let source = CrewSource::Pool(complexity);
        let draw_source = source.to_string();
        let candidates = reresolve_auto_candidates(rt, candidates, &subject)?;
        let Some(candidates) = creation_pool_filtered(rt, candidates) else {
            return Ok(None);
        };
        let candidates = creation_weighted(rt, candidates);
        let candidates = permitted_candidates(candidates, &draw_source, None)?;
        let selected = weighted_draw(&candidates, &draw_source, random)?;
        return Ok(Some(CreationCrewAssignment {
            crew: selected.crew.name.clone(),
            source,
        }));
    }
    if rt.admission_crew_settings().default_crew.is_none() {
        return Ok(None);
    }
    // A disabled default is not pinned onto the task: creation stays
    // possible on a host with no enabled crew, and the unset field lets
    // dispatch refuse against `workflow.default_crew` by name.
    let default = rt.lookup_crew_for_task(None, None)?;
    if !default.enabled {
        return Ok(None);
    }
    // A default no serving host can run is not pinned: the field stays
    // unset rather than assigning a crew every host would withhold. A
    // default only a follower can run is pinned, like a creation pool
    // draw, and waits for that follower. An explicit crew is returned
    // above and is never replaced.
    let declared = rt.declared_executor_host_os()?;
    if !task::crew_runs_on_serving_host(rt.stored(), &default, &declared) {
        return Ok(None);
    }
    Ok(Some(CreationCrewAssignment {
        crew: default.name,
        source: CrewSource::Default,
    }))
}

/// `task_os` narrowed to the OSes of the known hosts that carry
/// `requires_labels`, so a creation draw excludes a crew whose executor
/// `host_os` no such host runs, exactly as it does for `os:` tags. A task
/// with no label, invalid tags, or no carrier of a known OS keeps its
/// tag requirement.
fn label_narrowed_os(
    rt: &Stored,
    task_os: TaskOsRequirement,
    requires_labels: &[String],
) -> TaskOsRequirement {
    let Some(carriers) = label_carrier_oses(rt, requires_labels) else {
        return task_os;
    };
    if !task_os.invalid.is_empty() {
        return task_os;
    }
    let narrowed = if task_os.any_of.is_empty() {
        carriers
    } else {
        task_os.any_of.intersection(&carriers).copied().collect()
    };
    if narrowed.is_empty() {
        return task_os;
    }
    TaskOsRequirement {
        any_of: narrowed,
        ..task_os
    }
}

/// A creation draw's positive-weight members without this host's limited
/// providers, or `None` when none remain. Admission re-applies the
/// filter; the task keeps its pool source.
fn creation_pool_filtered(
    rt: &Host,
    mut candidates: Vec<CrewCandidate>,
) -> Option<Vec<CrewCandidate>> {
    let gate = task::provider_limit_gate(rt, chrono::Utc::now());
    candidates
        .retain(|candidate| candidate.weight > 0 && gate.limit_for(&candidate.crew).is_none());
    (!candidates.is_empty()).then_some(candidates)
}

/// A creation-seam pool draw's members, weighed by usage pressure
/// [ORB-17770] when it applies.
fn creation_weighted(rt: &Host, mut candidates: Vec<CrewCandidate>) -> Vec<CrewCandidate> {
    weighted_candidates(
        &mut candidates,
        None,
        &rt.provider_limit_policy().usage_pressure,
        || task::usage_pressure_read(rt, chrono::Utc::now()),
    );
    candidates
}
