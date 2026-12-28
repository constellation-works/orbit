//! Authenticate a stopped repair's branch adoption without reusing authority.

use orbit_common::SourceRepairAuthorityRefusal;
use orbit_types::workflow::{RunCompletion, run_completion};

use crate::app::run::get_job_run_backend;
use crate::app::run::read_run_state;
use crate::app::run::resume::source_repair::admission::refuse_authority;
use crate::app::run::resume::source_repair::*;
use crate::app::task;
use crate::runtime::Host;

/// Bounds and selected crew of one repair run's admission write-back.
struct AdmissionWriteBack<'a> {
    not_before: chrono::DateTime<Utc>,
    not_after: chrono::DateTime<Utc>,
    crew: &'a str,
}

/// Crew and source to restore when an entry is this run's admission write-back.
/// A `None` before value is a recorded empty field, not an unknown one.
struct WriteBackCrew<'a> {
    before_crew: Option<&'a str>,
    before_source: Option<&'a orbit_types::task::CrewSource>,
    after_crew: &'a str,
    after_source: &'a orbit_types::task::CrewSource,
}

pub(in crate::app::run::resume::source_repair) fn source_repair_adopted_binding_with(
    rt: &Host,
    source: &JobRun,
    task: &Task,
    worktree: &Value,
    adopted: &Value,
    history: Option<&[TaskHistoryEntry]>,
) -> Result<SourceRepairBinding, OrbitError> {
    let input = source
        .input
        .as_ref()
        .ok_or_else(|| refuse("repair source input missing"))?;
    let admission: SourceRepairAdmission = serde_json::from_value(input[SOURCE_REPAIR_KEY].clone())
        .map_err(|error| refuse(format!("unreadable prior repair admission: {error}")))?;
    let binding = &admission.binding;
    let entries = task::given_or_read_history(rt.stored(), &task.id, history)?;
    let reservations = orbit_types::workflow::source_repair_authorizations(&entries)
        .map_err(|error| refuse(format!("unreadable repair reservation: {error}")))?;
    let matching = reservations
        .iter()
        .filter(|record| record.request_key == admission.request_key)
        .collect::<Vec<_>>();
    // Run input alone is not operator authority. The resolver authenticates
    // the immutable system reservation and any fresh authorization; require
    // its unique link to this exact run as well.
    let links = entries
        .iter()
        .filter(|entry| entry.event == SOURCE_REPAIR_LINKED)
        .map(|entry| {
            SourceRepairLink::from_history_entry(entry).map(|link| (entry.by.as_str(), link))
        })
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| refuse(format!("unreadable prior repair link: {error}")))?;
    let linked = links
        .iter()
        .filter(|(_, link)| link.request_key == admission.request_key)
        .collect::<Vec<_>>();
    if matching.len() != 1
        || digest(matching[0])? != digest(&admission)?
        || linked.len() != 1
        || linked[0].0 != "system"
        || linked[0].1.run_id != source.run_id
        || binding.schema_version != 1
        || binding.workspace_id != rt.base().workspace_id()?
        || binding.task_id != task.id
        || rt.stored().automation_machine_identity() != Some(binding.machine_id.as_str())
        || source.retry_source_run_id.as_deref() != Some(binding.source_run_id.as_str())
        || binding.source_run_id == source.run_id
        || run_completion(input) != Some(RunCompletion::Review)
        || input["auto_fix"] != false
        || input[orbit_types::workflow::REVIEW_ADMISSION_KEY]
            != serde_json::to_value(&admission.review).map_err(|error| refuse(error.to_string()))?
    {
        return Err(refuse("prior repair admission or run link changed"));
    }
    // A successful publication's admission is historical provenance, not
    // authority over today's specification. Only explicit rework can admit
    // that source state; it binds current meaning in a fresh reservation.
    // Keep the original reservation, unique link and adoption authenticated
    // below, and retain the stricter rule for interrupted repair sources.
    if source.state != JobRunState::Success
        && !admitted_task_matches(
            task,
            &entries,
            &source.run_id,
            admission.authorized_at,
            &binding.task_digest,
            source.created_at,
            admitted_repair_crew(source),
        )?
    {
        return Err(refuse(
            "task meaning or scope changed since original repair admission",
        ));
    }
    let predecessor = get_job_run_backend(rt.stored(), &binding.source_run_id)?
        .ok_or_else(|| refuse("prior repair source missing"))?;
    let prior_state = read_run_state(rt.stored(), &binding.source_run_id)?
        .ok_or_else(|| refuse("prior repair source checkpoints missing"))?;
    let definition = source_repair_definition(rt, &predecessor)?;
    if run_evidence_digest(&predecessor, &prior_state, &definition)? != binding.source_digest {
        return Err(refuse("immutable prior repair source changed"));
    }
    let expected_failed_step_id = if admission.resident_repair_deadline().is_some() {
        "resident_source_repair"
    } else {
        "operator_source_repair"
    };
    if field(adopted, "phase")? != "candidate_resume"
        || field(adopted, "outcome")? != "resumed_repaired"
        || adopted.get("implement").and_then(Value::as_bool) != Some(true)
        || field(adopted, "source_run_id")? != binding.source_run_id
        || field(adopted, "source_branch")? != binding.branch
        || field(adopted, "source_sha")? != binding.candidate_head()
        || adopted
            .get("source_machine_id")
            .is_none_or(|value| !value.is_null())
        || field(adopted, "base_sha")? != field(worktree, "base_sha")?
        || field(adopted, "reused_branch")? != binding.branch
        || field(adopted, "reused_head_sha")? != binding.head_sha
        || field(adopted, "prior_pull_request")? != binding.pull_request
        || field(adopted, "prior_pull_request_head")? != binding.branch
        || adopted["repair"]["failed_step_id"] != expected_failed_step_id
    {
        return Err(refuse(
            "successful branch adoption disagrees with prior repair admission",
        ));
    }
    Ok(admission.binding)
}

/// Compare the admitted task while accounting only for this run's durable host
/// additions, system crew redraws, and this run's own admission crew
/// write-back. The task and the original reservation remain immutable here.
pub(in crate::app::run::resume::source_repair) fn admitted_task_matches(
    task: &Task,
    entries: &[TaskHistoryEntry],
    run_id: &str,
    authorized_at: chrono::DateTime<Utc>,
    expected: &str,
    run_created_at: chrono::DateTime<Utc>,
    admitted_crew: Option<&str>,
) -> Result<bool, OrbitError> {
    // Delivery legitimately appends selectors for changed files. Account
    // only for this attempt's system-recorded additions in memory; arbitrary
    // scope edits still change the original digest and no history is edited.
    let mut original_task = task.clone();
    for entry in entries.iter().rev().filter(|entry| {
        entry.by == "system"
            && entry.at >= authorized_at
            && entry.event == orbit_types::task::CONTEXT_FILES_WIDENED_EVENT
    }) {
        let widening =
            orbit_types::task::ContextFilesWidening::from_entry(entry).ok_or_else(|| {
                refuse_authority(SourceRepairAuthorityRefusal::HostWideningUnreadable)
            })?;
        if widening.run_id == run_id {
            for selector in widening.selectors {
                let index = original_task
                    .context_files
                    .iter()
                    .position(|s| s == &selector)
                    .ok_or_else(|| {
                        refuse_authority(SourceRepairAuthorityRefusal::HostSelectorRemoved)
                    })?;
                original_task.context_files.remove(index);
            }
        }
    }
    let write_back = admitted_crew.and_then(|crew| {
        admission_write_back_window(entries, run_id, authorized_at, run_created_at, crew)
    });
    match_task_before_admission_crew_changes(
        &original_task,
        entries,
        authorized_at,
        expected,
        write_back.as_ref(),
        false,
    )
}

/// The crew this run's admission recorded in `crew_selection`.
///
/// Admission writes that crew back onto the task when it differs from the
/// crew the reservation digested. Callers pass it so only that write-back is
/// reconciled; a missing selection fails closed.
pub(in crate::app::run::resume::source_repair) fn admitted_repair_crew(
    run: &JobRun,
) -> Option<&str> {
    let input = run.input.as_ref()?;
    input
        .get("crew_selection")
        .and_then(|selection| selection.get("crew"))
        .and_then(Value::as_str)
        .filter(|crew| !crew.is_empty())
}

/// Whether `task` digests to `expected` now or as it stood before any
/// unbroken run of the newest system crew redraws, and automatic
/// admission write-backs, recorded since `since`.
///
/// Admission redraws an automatic crew under usage pressure [ORB-17770] and
/// records it as a system `crew_redrawn` entry that keeps the crew's source.
/// An automatic admission draw records its source on a system
/// `crew_assigned` entry with no assignment cause. Neither
/// changes what the task is, so neither orphans an identity a preserved
/// publication bound earlier [ORB-18560]. Each is undone in memory, newest
/// first, only while it names the crew and source the task holds at that
/// point. A recognized change that names a different crew or source stops
/// the walk. An operator assignment, a caused reassignment, another redraw
/// reason outside the automatic admission set and a write-back whose before
/// fields were not recorded are left in place, so the digest still differs.
/// Tools and complexity are never undone.
///
/// Two more changes leave the published delivery as it was and are undone the
/// same way [ORB-42822]: admission releasing recovery-added selectors the
/// published candidate does not need, and a tag write that only sets or
/// removes the `no-drain` hold. Any other change of meaning still differs.
///
/// An ordinary published requeue has no `source_repair_linked` entry, so
/// this walk does not use the repair run's admission window.
pub(in crate::app::run::resume::source_repair) fn task_matches_preserved_publication(
    task: &Task,
    entries: &[TaskHistoryEntry],
    since: chrono::DateTime<Utc>,
    expected: &str,
) -> Result<bool, OrbitError> {
    match_task_before_admission_crew_changes(task, entries, since, expected, None, true)
}

/// [`task_matches_preserved_publication`], also undoing `write_back` when this
/// repair run's admission wrote the crew back after the reservation.
///
/// The digest definition stays [`task_digest`]. Only the in-memory crew and
/// its source are restored, and only for the one system `crew_assigned`
/// whose after-crew is the crew this run selected, recorded no earlier than
/// the run and the reservation and no later than this run's
/// `source_repair_linked` entry, with `crew_source` `redraw:*` and no
/// assignment cause. An operator or agent change, a write before the
/// reservation, a write tied to another run, and every other digest field
/// still refuse.
///
/// `reconcile_publication_write_back` additionally undoes released recovery
/// selectors, a `no-drain` hold, and a system
/// `crew_assigned` of an automatic admission source with no assignment cause and
/// known before fields, without that repair-run window. Ordinary published
/// adoption sets it. A repair run leaves it unset, so a write outside
/// `write_back` still refuses.
fn match_task_before_admission_crew_changes(
    task: &Task,
    entries: &[TaskHistoryEntry],
    since: chrono::DateTime<Utc>,
    expected: &str,
    write_back: Option<&AdmissionWriteBack<'_>>,
    reconcile_publication_write_back: bool,
) -> Result<bool, OrbitError> {
    let mut earlier = task.clone();
    if task_digest(&earlier)? == expected {
        return Ok(true);
    }
    for (index, entry) in entries
        .iter()
        .enumerate()
        .rev()
        .filter(|(_, entry)| entry.at >= since)
    {
        if reconcile_publication_write_back {
            if entry.by == "system"
                && let Some(released) = orbit_types::task::released_recovery_selectors(entry)
            {
                // Only what a recovery had added and nobody took over since
                // can go back; any other removal changed the task's scope.
                let outstanding =
                    orbit_types::task::outstanding_recovery_selectors(&entries[..index]);
                if outstanding.is_none_or(|added| {
                    released.iter().any(|selector| {
                        !added.contains_key(selector) || earlier.context_files.contains(selector)
                    })
                }) {
                    return Ok(false);
                }
                earlier.context_files.extend(released);
                if task_digest(&earlier)? == expected {
                    return Ok(true);
                }
                continue;
            }
            if let Some(change) = drain_hold_change(entry) {
                if tag_set(&earlier.tags) != tag_set(&change.tags) {
                    return Ok(false);
                }
                earlier.tags = change.previous;
                if task_digest(&earlier)? == expected {
                    return Ok(true);
                }
                continue;
            }
        }
        if entry.event == orbit_types::task::CREW_REDRAWN_EVENT {
            let Some((source, from, to)) = source_keeping_crew_redraw(entry) else {
                return Ok(false);
            };
            if earlier.crew.as_deref() != Some(to.as_str())
                || earlier.crew_source.as_ref() != Some(&source)
            {
                return Ok(false);
            }
            earlier.crew = Some(from);
            if task_digest(&earlier)? == expected {
                return Ok(true);
            }
            continue;
        }
        let restored = admission_write_back_restore(entry, write_back).or_else(|| {
            if reconcile_publication_write_back {
                publication_write_back_restore(entry)
            } else {
                None
            }
        });
        let Some(restored) = restored else {
            continue;
        };
        if earlier.crew.as_deref() != Some(restored.after_crew)
            || earlier.crew_source.as_ref() != Some(restored.after_source)
        {
            return Ok(false);
        }
        earlier.crew = restored.before_crew.map(str::to_string);
        earlier.crew_source = restored.before_source.cloned();
        if task_digest(&earlier)? == expected {
            return Ok(true);
        }
    }
    Ok(false)
}

fn tag_set(tags: &[String]) -> BTreeSet<&str> {
    tags.iter().map(String::as_str).collect()
}

/// A tag write whose only effect is to set or remove the `no-drain` hold. It
/// decides when the task may start, never what it delivers.
fn drain_hold_change(entry: &TaskHistoryEntry) -> Option<orbit_types::task::TagsChanged> {
    let change = orbit_types::task::TagsChanged::from_entry(entry).ok()??;
    tag_set(&change.previous)
        .symmetric_difference(&tag_set(&change.tags))
        .eq([&orbit_types::task::NO_DRAIN_TAG])
        .then_some(change)
}

/// The admission window of this repair run, when its link and selected crew
/// are both readable. Two links for the same run, a link that precedes the
/// run, or an unreadable link leave no window, so the write-back is not
/// reconciled.
fn admission_write_back_window<'a>(
    entries: &[TaskHistoryEntry],
    run_id: &str,
    since: chrono::DateTime<Utc>,
    run_created_at: chrono::DateTime<Utc>,
    admitted_crew: &'a str,
) -> Option<AdmissionWriteBack<'a>> {
    let mut linked_at = None;
    for entry in entries {
        if entry.by != "system" || entry.event != SOURCE_REPAIR_LINKED {
            continue;
        }
        let Ok(link) = SourceRepairLink::from_history_entry(entry) else {
            return None;
        };
        if link.run_id != run_id {
            continue;
        }
        if linked_at.replace(entry.at).is_some() {
            return None;
        }
    }
    let not_after = linked_at?;
    let not_before = since.max(run_created_at);
    (not_after >= not_before).then_some(AdmissionWriteBack {
        not_before,
        not_after,
        crew: admitted_crew,
    })
}

/// The crews and sources of a system `crew_assigned` entry whose typed decision
/// carries no assignment cause and knows every field.
///
/// A note with no typed decision and an unknown before field stay fail-closed;
/// a known empty before field restores as unset. Each caller decides which
/// after crew and source it may undo.
fn system_crew_write_back(entry: &TaskHistoryEntry) -> Option<WriteBackCrew<'_>> {
    if entry.by != "system" || entry.event != orbit_types::task::CREW_ASSIGNED_EVENT {
        return None;
    }
    let orbit_types::task::TaskDecision::CrewAssignment(recorded) = entry.decision.as_ref()? else {
        return None;
    };
    if recorded.cause.is_some() {
        return None;
    }
    use orbit_types::task::CrewAssignmentField::{BeforeCrew, BeforeSource};
    if !recorded.is_known(BeforeCrew) || !recorded.is_known(BeforeSource) {
        return None;
    }
    Some(WriteBackCrew {
        before_crew: recorded.before.crew.as_deref(),
        before_source: recorded.before.source.as_ref(),
        after_crew: recorded.known_after_crew()?,
        after_source: recorded.known_after_source()?,
    })
}

/// The crew a system `crew_assigned` entry inside `window` wrote back at
/// admission, borrowed from the entry's typed decision.
///
/// The entry must pass [`system_crew_write_back`], move the source to
/// `redraw:*` and name the admitted crew. A provider-limit reassignment, an
/// explicit pin, a backfill and an experiment overlay do not match.
fn admission_write_back_restore<'a>(
    entry: &'a TaskHistoryEntry,
    window: Option<&AdmissionWriteBack<'_>>,
) -> Option<WriteBackCrew<'a>> {
    let window = window?;
    if entry.at < window.not_before || entry.at > window.not_after {
        return None;
    }
    system_crew_write_back(entry).filter(|write_back| {
        matches!(
            write_back.after_source,
            orbit_types::task::CrewSource::Redraw(_)
        ) && write_back.after_crew == window.crew
    })
}

/// An automatic admission write-back an ordinary published requeue can
/// undo without a repair link.
///
/// Only recognized automatic draw sources are accepted; explicit run crews,
/// other sources and entries [`system_crew_write_back`] rejects fail closed.
fn publication_write_back_restore(entry: &TaskHistoryEntry) -> Option<WriteBackCrew<'_>> {
    system_crew_write_back(entry).filter(|write_back| {
        matches!(
            write_back.after_source,
            orbit_types::task::CrewSource::Experiment { .. }
                | orbit_types::task::CrewSource::Redraw(
                    orbit_types::task::RedrawReason::ProviderLimit
                        | orbit_types::task::RedrawReason::ProviderHold
                        | orbit_types::task::RedrawReason::Allowlist
                        | orbit_types::task::RedrawReason::UsagePressure
                        | orbit_types::task::RedrawReason::Pool
                )
        )
    })
}

/// `(source, from, to)` of a system `crew_redrawn` entry that kept the crew's
/// source, as `persist_usage_pressure_redraw` records it.
fn source_keeping_crew_redraw(
    entry: &TaskHistoryEntry,
) -> Option<(orbit_types::task::CrewSource, String, String)> {
    if entry.by != "system" {
        return None;
    }
    let redraw = orbit_types::task::RecordedCrewAssignment::from_entry(entry)?;
    let source = redraw.known_before_source()?;
    let from = redraw.known_before_crew().filter(|from| !from.is_empty())?;
    let to = redraw.known_after_crew().filter(|to| !to.is_empty())?;
    (redraw.known_after_source() == Some(source))
        .then(|| (source.clone(), from.to_string(), to.to_string()))
}
