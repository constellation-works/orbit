//! The full task record JSON every read surface serves.

use orbit_common::OrbitError;
use orbit_types::task::{
    ACT_COUNCIL_BALLOT_EVENT, ActCouncilBallot, DecisionGate, DecisionRequestState, Task,
    TaskComment, TaskHistoryEntry, TaskStatus, decision_requests_from_history,
    serialize_task_artifacts, task_artifact_manifest_json, task_base_json,
    task_show_record_field_json, task_show_reference_field_json, unknown_task_show_field_message,
};
use serde_json::{Map, Value};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use super::{TaskOsReadout, TaskRow};
use crate::app::port::TaskAutomation;
use crate::app::port::TaskExperiment;
use crate::app::port::TaskReview;
use crate::app::task;
use crate::app::task::TaskAutomationPort;
use crate::app::task::pilot;
use crate::app::task::pilot::observe_task_pilot_audit;
use crate::app::task::pilot::observe_task_pilot_warning_findings;
use crate::app::task::pilot::pilot_admission_hold_with_audit;
use crate::app::task::pilot::pilot_notes_readout;
use crate::app::task::pilot::task_pilot_audit;
use crate::app::task::task_fields_response_json_projected_hydrated;
use crate::app::task::{TaskExperimentPort, TaskReviewPort};
use crate::runtime::Run;
use crate::runtime::Stored;

fn with_task_show_extras(
    rt: &Run,
    row: &TaskRow,
    object: Map<String, Value>,
) -> Result<Map<String, Value>, OrbitError> {
    with_task_show_extras_with_pilot(rt, row, object, false)
}

fn with_task_show_extras_with_pilot(
    rt: &Run,
    row: &TaskRow,
    mut object: Map<String, Value>,
    observational: bool,
) -> Result<Map<String, Value>, OrbitError> {
    object.insert(
        "experiments".into(),
        serde_json::to_value(TaskExperiment(rt).task_experiment_assignment_readout(&row.task.id)?)
            .map_err(serialize_error("experiments"))?,
    );
    if let Some(block) = task::block_json(row) {
        object.insert("block".to_string(), block);
    }
    if let Some(next) = task::blocked_next_step(rt, &row.task, &row.history) {
        object.insert(
            "next_step".to_string(),
            serde_json::to_value(next).map_err(serialize_error("next_step"))?,
        );
    }
    if let Some(record) = task::FinalRecoveryRecord::last(&row.history) {
        object.insert("final_recovery".to_string(), final_recovery_json(&record));
    }
    if let Some(hold) =
        orbit_types::workflow::current_completion_hold(row.task.status, &row.history)
    {
        object.insert(
            "completion_hold".to_string(),
            serde_json::to_value(hold).map_err(serialize_error("completion_hold"))?,
        );
    }
    if let Some(owed) = super::owed_criteria_json(&row.history)? {
        object.insert("owed_criteria".to_string(), owed);
    }
    if row
        .history
        .iter()
        .any(|entry| entry.event == orbit_types::task::DECISION_REQUESTED_EVENT)
    {
        let (open, unreadable_pilot_evidence) = if observational {
            let projected = task::observe_local_task_decision_requests_in(
                rt,
                &row.task,
                &row.history,
                &row.comments,
                &row.artifacts,
                chrono::Utc::now(),
            )?;
            (
                task::open_decision_summaries_json(&projected.requests),
                projected.unreadable_pilot_evidence,
            )
        } else {
            let projected = task::show_task_decision_requests_in(
                rt,
                &row.task,
                &row.history,
                &row.comments,
                chrono::Utc::now(),
            )?;
            (
                task::open_decisions_compact_json(&projected.requests),
                projected.unreadable_pilot_evidence,
            )
        };
        task::insert_projected_open_decisions(&mut object, open, unreadable_pilot_evidence);
    }
    if let Some(notes) =
        pilot_notes_readout(rt.stored(), &row.task.id, &row.comments, observational)
    {
        object.insert("pilot_notes".into(), notes);
    }
    if let Some(url) = crate::runtime::task_permalink_url(rt.base(), &row.task.id) {
        object.insert("url".to_string(), Value::String(url));
    }
    Ok(object)
}

/// `task` with its comment, history and artifact sidecars read from this
/// runtime's stores.
pub fn task_row_with_sidecars(rt: &Stored, task: Task) -> Result<TaskRow, OrbitError> {
    let comments = task::get_task_comments(rt, &task.id)?;
    let history = task::get_task_history(rt, &task.id)?;
    let artifacts = task::get_task_artifact_manifest(rt, &task.id)?;
    Ok(TaskRow {
        task,
        comments,
        history,
        artifacts,
    })
}

/// The dashboard's show projection observes pilot evidence from settled
/// bundles so a warning or admission-hold hint cannot wait on task commits.
pub(crate) fn observe_task_show_json(
    rt: &Run,
    row: &TaskRow,
    status_by_id: &BTreeMap<String, TaskStatus>,
) -> Result<Map<String, Value>, OrbitError> {
    let object = task_record_json_with_pilot(rt, row, status_by_id, true)?;
    with_task_show_extras_with_pilot(rt, row, object, true)
}

/// The full task record with its pilot evidence read either coordinated
/// (`observational` false) or from settled bundles (`observational` true).
fn task_record_json_with_pilot(
    rt: &Run,
    row: &TaskRow,
    status_by_id: &BTreeMap<String, TaskStatus>,
    observational: bool,
) -> Result<Map<String, Value>, OrbitError> {
    let task = &row.task;
    let mut object = task_base_json(task, status_by_id, TaskAutomation(rt).task_pilot_state());
    if let Some(actor) = creation_actor(&row.history) {
        object.insert(
            "actor".into(),
            serde_json::to_value(actor).map_err(serialize_error("actor"))?,
        );
    }
    if let Some(at) = orbit_types::task::task_started_at(&row.history) {
        object.insert("started_at".into(), serde_json::json!(at));
    }
    if let Some(at) = task.not_before {
        object.insert(
            "scheduled_hold".into(),
            serde_json::json!(
                task.status == TaskStatus::Backlog
                    && at > chrono::Utc::now()
                    && !orbit_types::task::schedule_overridden(&row.history, at)
            ),
        );
    }
    TaskOsReadout::new(rt.host())?.insert_into(task, &mut object);
    // Read projections must tolerate corrupt pilot receipts: the CLI contract
    // keeps malformed task-pilot comments as ordinary text (see orbit-cli
    // `pilot_comment_rendering`). A strict decode failure therefore means "no
    // resolvable hold", not a failed record. Other errors still propagate.
    let resolvable_pilot_admission_hold = if task.status.is_terminal() {
        false
    } else {
        match pilot_admission_hold_with_audit(
            rt.host(),
            task,
            &row.comments,
            &|| Ok(row.history.clone()),
            &|receipt| {
                if observational {
                    observe_task_pilot_audit(rt.stored(), &task.id, receipt)
                } else {
                    task_pilot_audit(rt.stored(), &task.id, receipt)
                }
            },
        ) {
            Ok(hold) => hold.is_some_and(|hold| hold.is_resolvable()),
            Err(error) => {
                let _ = error.degrade_read_projection()?;
                false
            }
        }
    };
    object.insert(
        "resolvable_pilot_admission_hold".into(),
        serde_json::json!(resolvable_pilot_admission_hold),
    );
    let warnings = if observational {
        observe_task_pilot_warning_findings(rt.stored(), task, &row.comments)
    } else {
        pilot::task_pilot_warning_findings(rt.stored(), task, &row.comments, &|id| {
            task_is_done(rt.stored(), Some(status_by_id), id)
        })
    };
    object.insert("pilot_warnings".into(), serde_json::json!(warnings));
    object.insert("comments".to_string(), comments_json(&row.comments)?);
    object.insert("history".to_string(), history_json(task, &row.history)?);
    object.insert(
        "artifacts".to_string(),
        task_artifact_manifest_json(&row.artifacts),
    );
    if let Some(review) = TaskReview(rt).task_review_evidence(task, &row.artifacts)? {
        object.insert("review".to_string(), review);
    }
    rt.host().task_crew_read(task).insert_into(&mut object);
    Ok(object)
}

/// The full task record: the shared base ([`task_base_json`]), the
/// `comments`, `history` and `artifacts` sidecars, the settled before-PR
/// `review` gate when one exists [ORB-11333], and the host-local crew
/// enrichment ([`crate::runtime::Host::task_crew_read`]).
///
/// A single-task show serves [`task_show_json`], which is this record plus
/// `block`, `next_step` and `final_recovery`. Writes and list rows stay on this record.
pub fn task_record_json(
    runtime: &Run,
    row: &TaskRow,
    status_by_id: &BTreeMap<String, TaskStatus>,
) -> Result<Map<String, Value>, OrbitError> {
    task_record_json_with_pilot(runtime, row, status_by_id, false)
}

/// The show record: `task_record_json` plus the operator guidance only a
/// single-task readout carries.
///
/// `block` explains the latest block or escalation (reason, time and source).
/// `next_step` says what to do about a task a failed run left `blocked`.
/// `final_recovery` is the last automated final-recovery decision, with
/// `run_id`, `decision`, `outcome`, `fault` (`unknown` on an older decision),
/// `fault_evidence`, `fault_judged_by` and `at`. `completion_hold` is the
/// `completion.hold` rule and match that kept a completion-authorized run's
/// task in `review`, while it is still there. `owed_criteria` lists each
/// criterion the delivery owes after deploy, with its host, command, target
/// and state. Each key is present only when it applies. `orbit task show`, `orbit.task.show`, `GET /api/tasks/:id` and a
/// routed remote show all serve this record and add only their own extras; the
/// unprojected tool answer also bounds it
/// ([`serialize_task_show`](super::json::serialize_task_show)).
pub fn task_show_json(
    runtime: &Run,
    row: &TaskRow,
    status_by_id: &BTreeMap<String, TaskStatus>,
) -> Result<Map<String, Value>, OrbitError> {
    let object = task_record_json(runtime, row, status_by_id)?;
    with_task_show_extras(runtime, row, object)
}

/// The last final-recovery decision as `task show` and the `final_recovery`
/// projection serve it. It names no crew or model, so a fault audit can read
/// it blind to the implementer's model.
fn final_recovery_json(record: &task::FinalRecoveryRecord) -> Value {
    serde_json::json!({
        "run_id": record.run_id,
        "decision": record.decision,
        "outcome": record.outcome,
        "fault": record.fault,
        "fault_evidence": record.fault_evidence,
        "fault_judged_by": record.fault_judged_by,
        "at": record.at,
    })
}

/// One `orbit.task.show` / `orbit task show --fields` projection over
/// sidecars the caller already hydrated in `row`: history, comments and
/// artifacts answer from the row instead of re-reading the store. `row` must
/// belong to `task`. Fields that carry no sidecar, and every field when `row`
/// is `None`, read sidecars on demand, with `artifacts` in its bounded
/// metadata form; the crew enrichments answer `null` where their case does
/// not apply. `resolved_dependencies` and `relations` need `status_by_id`,
/// which a caller may leave out when it selects neither. A record field
/// answers the value [`task_base_json`] carries for it.
pub(crate) fn task_show_field_json_with_row(
    runtime: &Run,
    task: &Task,
    row: Option<&TaskRow>,
    field: &str,
    status_by_id: Option<&BTreeMap<String, TaskStatus>>,
) -> Result<Value, OrbitError> {
    match field {
        "actor" => {
            let history;
            let events = match row {
                Some(row) => &row.history,
                None => {
                    history = task::get_task_history(runtime.stored(), &task.id)?;
                    &history
                }
            };
            serde_json::to_value(creation_actor(events)).map_err(serialize_error("actor"))
        }
        "readiness" => Ok(orbit_types::task::task_readiness_json(
            task,
            TaskAutomation(runtime).task_pilot_state(),
        )
        .unwrap_or(Value::Null)),
        "scheduled_hold" => {
            let held = if task.status == TaskStatus::Backlog
                && let Some(at) = task.scheduled_after(chrono::Utc::now())
            {
                let history_owned;
                let history: &[orbit_types::task::TaskHistoryEntry] = match row {
                    Some(row) => &row.history,
                    None => {
                        history_owned = task::get_task_history(runtime.stored(), &task.id)?;
                        &history_owned
                    }
                };
                !orbit_types::task::schedule_overridden(history, at)
            } else {
                false
            };
            Ok(serde_json::json!(held))
        }
        "started_at" => {
            let history_owned;
            let history: &[orbit_types::task::TaskHistoryEntry] = match row {
                Some(row) => &row.history,
                None => {
                    history_owned = task::get_task_history(runtime.stored(), &task.id)?;
                    &history_owned
                }
            };
            Ok(serde_json::json!(orbit_types::task::task_started_at(
                history
            )))
        }
        "experiments" => serde_json::to_value(
            TaskExperiment(runtime).task_experiment_assignment_readout(&task.id)?,
        )
        .map_err(serialize_error("experiments")),
        "pilot_warnings" => {
            let comments_owned;
            let comments: &[orbit_types::task::TaskComment] = match row {
                Some(row) => &row.comments,
                None => {
                    comments_owned = task::get_task_comments(runtime.stored(), &task.id)?;
                    &comments_owned
                }
            };
            Ok(serde_json::json!(pilot::task_pilot_warning_findings(
                runtime.stored(),
                task,
                comments,
                &|id: &str| task_is_done(runtime.stored(), status_by_id, id),
            )))
        }
        "pilot_notes" => {
            let comments_owned;
            let comments: &[orbit_types::task::TaskComment] = match row {
                Some(row) => &row.comments,
                None => {
                    comments_owned = task::get_task_comments(runtime.stored(), &task.id)?;
                    &comments_owned
                }
            };
            Ok(
                pilot_notes_readout(runtime.stored(), &task.id, comments, false)
                    .unwrap_or(Value::Null),
            )
        }
        "os_requirement" => Ok(TaskOsReadout::new(runtime.host())?.requirement(task)),
        "placement_wait" => Ok(TaskOsReadout::new(runtime.host())?
            .placement_wait(task)
            .map_or(Value::Null, Value::String)),
        // Not hydrated: the store read is what surfaces a bundle whose
        // decision evidence is unreadable (a dangling pilot artifact), which
        // a list projection must mark unknown rather than answer from the
        // sidecars alone. `task_show_json` uses the `_in` form separately.
        "open_decisions" => task::open_decisions_json(runtime, &task.id),
        "final_recovery" => {
            let history_owned;
            let history: &[orbit_types::task::TaskHistoryEntry] = match row {
                Some(row) => &row.history,
                None => {
                    history_owned = task::get_task_history(runtime.stored(), &task.id)?;
                    &history_owned
                }
            };
            Ok(task::FinalRecoveryRecord::last(history)
                .map_or(Value::Null, |record| final_recovery_json(&record)))
        }
        "completion_hold" => {
            let history_owned;
            let history: &[orbit_types::task::TaskHistoryEntry] = match row {
                Some(row) => &row.history,
                None => {
                    history_owned = task::get_task_history(runtime.stored(), &task.id)?;
                    &history_owned
                }
            };
            orbit_types::workflow::current_completion_hold(task.status, history)
                .map_or(Ok(Value::Null), |hold| {
                    serde_json::to_value(hold).map_err(serialize_error("completion_hold"))
                })
        }
        "workspace" => {
            // An open that loaded the registry carries its answer, a miss
            // included; reloading here would race the binding.
            let identity = match runtime.base().opened_registered_workspace() {
                Some(opened) => {
                    opened.map(|(id, name)| serde_json::json!({"id": id, "name": name}))
                }
                None => {
                    let path = orbit_registry::workspace_registry::registry_path_for(
                        &runtime.base().global_root(),
                    );
                    orbit_registry::workspace_registry::load_registry_from_read_only(&path)
                        .ok()
                        .and_then(|load| {
                            orbit_registry::workspace_registry::find_workspace_by_path(
                                &load.registry,
                                &runtime.base().paths().repo_root,
                            )
                            .map(|workspace| {
                                serde_json::json!({"id": workspace.id, "name": workspace.name})
                            })
                        })
                }
            };
            Ok(identity.unwrap_or(Value::Null))
        }
        "comments" => match row {
            Some(row) => comments_json(&row.comments),
            None => comments_json(&task::get_task_comments(runtime.stored(), &task.id)?),
        },
        "history" => match row {
            Some(row) => history_json(task, &row.history),
            None => history_json(task, &task::get_task_history(runtime.stored(), &task.id)?),
        },
        "artifacts" => match row {
            Some(row) => Ok(serialize_task_artifacts(&row.artifacts)),
            None => Ok(serialize_task_artifacts(&task::get_task_artifact_manifest(
                runtime.stored(),
                &task.id,
            )?)),
        },
        "resolved_dependencies" | "relations" => {
            let status_by_id = status_by_id.ok_or_else(|| {
                OrbitError::Execution(format!("missing task status index for {field}"))
            })?;
            Ok(task_show_reference_field_json(task, field, status_by_id).unwrap_or(Value::Null))
        }
        other => task_show_record_field_json(task, other)
            .or_else(|| runtime.host().task_crew_field_json(task, other))
            .ok_or_else(|| OrbitError::InvalidInput(unknown_task_show_field_message(other))),
    }
}

fn serialize_error(label: &'static str) -> impl FnOnce(serde_json::Error) -> OrbitError {
    move |error| OrbitError::Execution(format!("serialize task {label}: {error}"))
}

/// The `history` projection of a task record: [`visible_history`], with each
/// entry serialized as stored.
fn history_json(task: &Task, history: &[TaskHistoryEntry]) -> Result<Value, OrbitError> {
    serde_json::to_value(visible_history(task, history)).map_err(serialize_error("history"))
}

/// The entries of `history` a task read may show, for every view that serves,
/// pages or counts it. Act-council ballots stay sealed while their request is
/// open, so `act_council_ballot` entries for open act requests are withheld
/// until that request closes.
///
/// Request state is read from the history itself: pass the stored task and its
/// whole history, before paging or clipping either.
pub(super) fn visible_history<'a>(
    task: &Task,
    history: &'a [TaskHistoryEntry],
) -> Cow<'a, [TaskHistoryEntry]> {
    if !history
        .iter()
        .any(|entry| entry.event == ACT_COUNCIL_BALLOT_EVENT)
    {
        return Cow::Borrowed(history);
    }
    let requests = decision_requests_from_history(task, history, None, chrono::Utc::now());
    let open_act_requests: BTreeSet<&str> = requests
        .iter()
        .filter(|request| {
            request.gate == DecisionGate::ActRequest && request.state == DecisionRequestState::Open
        })
        .map(|request| request.id.as_str())
        .collect();
    if open_act_requests.is_empty() {
        return Cow::Borrowed(history);
    }
    history
        .iter()
        .filter(|entry| {
            if entry.event != ACT_COUNCIL_BALLOT_EVENT {
                return true;
            }
            let sealed = match entry.operation_id.as_deref().filter(|id| !id.is_empty()) {
                Some(id) => open_act_requests.contains(id),
                None => entry
                    .note
                    .as_deref()
                    .and_then(|note| serde_json::from_str::<ActCouncilBallot>(note).ok())
                    .is_none_or(|ballot| {
                        open_act_requests.contains(ballot.ballot.request_id.as_str())
                    }),
            };
            !sealed
        })
        .cloned()
        .collect()
}

/// The `comments` projection of a task record. A task-pilot receipt keeps its
/// stored `message` (the raw view, and the digest the audit reads) and adds a
/// `pilot` object with the summary readers show and the receipt's structured
/// fields. Every other comment serializes as stored.
fn comments_json(comments: &[TaskComment]) -> Result<Value, OrbitError> {
    comments
        .iter()
        .map(|comment| {
            let mut value = serde_json::to_value(comment).map_err(serialize_error("comments"))?;
            if let Some(view) = comment.pilot_comment_view() {
                let view = serde_json::to_value(view).map_err(serialize_error("comments"))?;
                if let Some(object) = value.as_object_mut() {
                    object.insert("pilot".into(), view);
                }
            }
            Ok(value)
        })
        .collect::<Result<Vec<_>, OrbitError>>()
        .map(Value::Array)
}

/// A list projection preserves the row and marks unreadable fields as unknown,
/// with a warning, rather than discarding every healthy task in the page.
/// Fields backed by the hydrated task row reuse its history, comment and
/// artifact sidecars; dependency status fields use the page's shared status
/// index without a per-row index query. Other projections can still need fresh
/// runtime-derived data: experiments, OS and placement readouts, crew
/// enrichment (`resolved_crew`, `crew_model`, `crew_unresolved`), and the
/// deliberate store read for `open_decisions`, which keeps unreadable decision
/// evidence unknown and warning-producing. Pilot prerequisite warnings use
/// the shared index when it contains the prerequisite and fall back to a
/// runtime status lookup when it does not.
pub(crate) fn task_listing_field_json(
    runtime: &Run,
    row: &TaskRow,
    field: &str,
    status_by_id: &BTreeMap<String, TaskStatus>,
    warnings: &mut Vec<String>,
) -> Result<Value, OrbitError> {
    // The single-task projection stays strict; a listing isolates the row.
    let result = if field == "open_decisions" {
        task::listed_open_decisions_json(runtime, &row.task.id, warnings)
    } else {
        task_fields_response_json_projected_hydrated(
            runtime,
            &row.task,
            Some(row),
            &[field.to_string()],
            false,
            Some(status_by_id),
        )
    };
    Ok(super::row::task_bundle_scan_result(result, warnings)?.unwrap_or(Value::Null))
}

fn task_is_done(
    runtime: &Stored,
    status_by_id: Option<&BTreeMap<String, TaskStatus>>,
    id: &str,
) -> bool {
    status_by_id
        .and_then(|index| index.get(id).copied())
        .map(|status| status == TaskStatus::Done)
        .unwrap_or_else(|| task::warning_prerequisite_is_done(runtime, id))
}

fn creation_actor(
    history: &[orbit_types::task::TaskHistoryEntry],
) -> Option<&orbit_types::identity::RecordActor> {
    history
        .iter()
        .find(|event| event.event == "created")?
        .actor
        .as_deref()
}
