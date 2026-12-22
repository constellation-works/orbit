use orbit_types::task::Task;
use std::collections::BTreeSet;

/// Render task-scoped orchestration attribution from the explicit ownership
/// record. Creation and implementation provenance are separate identities, so
/// neither can establish a model for the task's orchestrator.
/// The bare orchestrator identities for a typed `Orchestrated-By` trailer
/// value: distinct sorted identities with no key prefix. `Trailer::render`
/// adds the key, so commit producers must use this rather than
/// `orchestration_trailer`.
pub(in crate::executor::automation::vcs) fn orchestration_trailer_value(
    tasks: &[Task],
) -> Option<String> {
    let values = tasks
        .iter()
        .filter_map(orchestration_attribution)
        .collect::<BTreeSet<_>>();

    (!values.is_empty()).then(|| values.into_iter().collect::<Vec<_>>().join(", "))
}

/// The fully formatted `Orchestrated-By: …` line for PR bodies, which append
/// the line directly rather than rendering a typed trailer.
pub(in crate::executor::automation::vcs) fn orchestration_trailer(
    tasks: &[Task],
) -> Option<String> {
    orchestration_trailer_value(tasks).map(|value| format!("Orchestrated-By: {value}"))
}

fn orchestration_attribution(task: &Task) -> Option<String> {
    trailer_value(task.orchestrator.as_deref())
}

fn trailer_value(value: Option<&str>) -> Option<String> {
    let value = value?.trim();
    (!value.is_empty() && !value.contains(['\r', '\n'])).then(|| value.to_string())
}
