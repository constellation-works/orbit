//! A source repair's own admission crew write-back is not a change of task meaning.
//!
//! Admission records the reservation, then may assign a different crew and
//! append a system `crew_assigned` entry (`redraw:*`, no assignment cause)
//! before `source_repair_linked`. That write-back is this run's own bookkeeping.
//! An operator pin, a meaning edit, and a system assignment from before the
//! reservation or from another run still refuse.

use orbit_core::app::task::TaskUpdateParams;
use orbit_store::contract::{TaskDocumentUpdateParams, TaskHistoryUpdateParams};
use orbit_types::task::{
    CREW_ASSIGNED_EVENT, CrewAssignmentField, CrewAssignmentState, CrewSource,
    RecordedCrewAssignment, RedrawReason, TaskComplexity, TaskDecision, TaskHistoryEntry,
};
use orbit_types::telemetry::{ProviderLimitObservation, ProviderLimitSource};
use orbit_types::workflow::{SOURCE_REPAIR_KEY, SOURCE_REPAIR_LINKED, SOURCE_REPAIR_RESERVED};

use super::*;

const REFUSAL: &str = "task meaning changed";

/// The crew a provider-limit admission write-back leaves, as on the recorded
/// repairs. It is not a configured fixture crew: the document store writes it,
/// the same way the production write-back does.
const REPLACEMENT: &str = "terra";

struct Admitted {
    id: String,
    /// The crew observed on the task after admission. With `unset` this is the
    /// crew the admission write-back assigned; the reservation digested the
    /// known-empty before crew asserted in the typed history.
    from: Option<String>,
    /// The crew source observed on the task after admission. With `unset` this
    /// is the write-back source (for example `redraw:provider_limit`); the
    /// reservation digested the known-empty before source asserted in the
    /// typed history.
    from_source: Option<CrewSource>,
    authorized_at: chrono::DateTime<Utc>,
    not_before: chrono::DateTime<Utc>,
    not_after: chrono::DateTime<Utc>,
}

/// Which run the injected write-back is tied to.
#[derive(Clone, Copy)]
enum Tie {
    /// After-crew is the crew this run selected, inside its admission window.
    ThisRun,
    /// The run selected the replacement, but the entry precedes the reservation.
    BeforeReservation,
    /// The entry is inside the window, but this run kept its original crew.
    OtherRun,
    /// As [`Tie::ThisRun`], but the entry did not record the crew before it.
    UnknownBeforeCrew,
}

fn admit(f: &Fixture) -> Admitted {
    admit_with(f, false)
}

/// Admit the repair; with `unset`, the task has no crew or source when the
/// binding is inspected and the reservation digests that empty state.
fn admit_with(f: &Fixture, unset: bool) -> Admitted {
    if unset {
        f.runtime
            .stored()
            .stores()
            .task_documents()
            .update_task_document(
                &f.task,
                TaskDocumentUpdateParams {
                    actor: "system".into(),
                    crew: Some(None),
                    crew_source: Some(None),
                    ..Default::default()
                },
            )
            .unwrap();
    }
    let submitted = orbit_core::adapter::tool_execution::run_tool_as_human(
        &f.runtime,
        "orbit.workflow.run.resume",
        f.submit(f.inspect()),
    )
    .unwrap();
    let id = submitted["run_id"].as_str().unwrap().to_string();
    f.wait(&id);
    let run = orbit_core::app::run::show_job_run_observed(f.runtime.stored(), &id).unwrap();
    let input = run.input.as_ref().unwrap();
    let authorized_at: chrono::DateTime<Utc> =
        serde_json::from_value(input[SOURCE_REPAIR_KEY]["authorized_at"].clone())
            .expect("reservation authorized_at");
    let history = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
    let linked = history
        .iter()
        .find(|entry| {
            entry.by == "system"
                && entry.event == SOURCE_REPAIR_LINKED
                && entry.note.as_deref().is_some_and(|note| note.contains(&id))
        })
        .expect("source_repair_linked");
    assert!(
        history
            .iter()
            .any(|entry| entry.event == SOURCE_REPAIR_RESERVED),
        "the reservation is durable before the write-back"
    );
    let not_before = authorized_at.max(run.created_at);
    assert!(
        not_before <= linked.at,
        "the link closes the admission window"
    );
    let task = task::get_task(f.runtime.stored(), &f.task).unwrap();
    let selected = input["crew_selection"]["crew"].as_str().unwrap();
    let from = task.crew.clone();
    if !unset {
        assert_eq!(
            Some(selected),
            from.as_deref(),
            "fixture admission keeps the crew the reservation digested"
        );
    }
    assert_ne!(from.as_deref(), Some(REPLACEMENT));
    Admitted {
        id,
        from,
        from_source: task.crew_source.clone(),
        authorized_at,
        not_before,
        not_after: linked.at,
    }
}

/// Record the durable shape `write_task_crew` writes for a provider-limit
/// redraw, and point this run's selection at the crew the case claims.
fn write_back(f: &Fixture, admitted: &Admitted, tie: Tie) {
    let (at, select_replacement) = match tie {
        Tie::ThisRun | Tie::UnknownBeforeCrew => (admitted.not_before, true),
        Tie::BeforeReservation => (admitted.authorized_at - chrono::Duration::seconds(1), true),
        Tie::OtherRun => (admitted.not_after, false),
    };
    let after_source = CrewSource::Redraw(RedrawReason::ProviderLimit);
    let mut recorded = RecordedCrewAssignment::new(
        CrewAssignmentState::new(admitted.from.clone(), admitted.from_source.clone()),
        CrewAssignmentState::new(Some(REPLACEMENT.into()), Some(after_source.clone())),
    );
    if matches!(tie, Tie::UnknownBeforeCrew) {
        recorded.unknown.push(CrewAssignmentField::BeforeCrew);
    }
    let stores = f.runtime.stored().stores();
    stores
        .task_documents()
        .update_task_document(
            &f.task,
            TaskDocumentUpdateParams {
                actor: "system".into(),
                crew: Some(Some(REPLACEMENT.into())),
                crew_source: Some(Some(after_source.clone())),
                ..Default::default()
            },
        )
        .unwrap();
    stores
        .task_history()
        .update_task_history(
            &f.task,
            TaskHistoryUpdateParams {
                actor: "system".into(),
                append_history: vec![
                    TaskHistoryEntry::new(at, "system", CREW_ASSIGNED_EVENT)
                        .with_note(Some(format!(
                            "crew changed from `{}` to `{REPLACEMENT}` at admission (provider_limit)",
                            admitted.from.as_deref().unwrap_or("(none)")
                        )))
                        .with_decision(Some(TaskDecision::CrewAssignment(recorded))),
                ],
                ..Default::default()
            },
        )
        .unwrap();
    if select_replacement {
        let mut run =
            orbit_core::app::run::show_job_run_observed(f.runtime.stored(), &admitted.id).unwrap();
        let input = run.input.as_mut().unwrap();
        input["crew"] = json!(REPLACEMENT);
        input["crew_selection"]["crew"] = json!(REPLACEMENT);
        f.runtime
            .stored()
            .sqlite_store()
            .unwrap()
            .write(|tx| {
                tx.job_run()
                    .put(&f.runtime.base().workspace_id().unwrap(), &run, None)
            })
            .unwrap();
    }
    let selected = orbit_core::app::run::show_job_run_observed(f.runtime.stored(), &admitted.id)
        .unwrap()
        .input
        .unwrap()["crew_selection"]["crew"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        selected,
        if select_replacement {
            REPLACEMENT
        } else {
            admitted.from.as_deref().unwrap()
        }
    );
}

fn resume_input(f: &Fixture, id: &str, setup: &Value) -> Value {
    json!({
        "job_run_id": id,
        "task_ids": [f.task],
        "workspace_path": setup["workspace_path"],
        "base_sha": setup["base_sha"],
        "prior_job_run_id": f.source.run_id
    })
}

/// Reopen the settled substitute run. Meaning edits go through the task API
/// first: once this run is live again, a source-repair owner refuses a
/// `context_files` replacement before it can reach the digest check.
fn prepare(f: &Fixture, id: &str) -> Value {
    f.start_actions(id);
    f.action(
        "worktree_setup",
        json!({"job_run_id": id, "task_ids": [f.task], "base": "main", "base_sync": "remote"}),
    )
}

fn assert_refused(f: &Fixture, id: &str) {
    let setup = prepare(f, id);
    let error = f.action_error("candidate_resume", resume_input(f, id, &setup));
    assert!(error.contains(REFUSAL), "{error}");
}

/// The provider-limit write-back recorded after this run's reservation passes
/// `candidate_resume`. The same fixture was refused `task meaning changed`.
pub(super) fn provider_limit_write_back_passes_candidate_resume() {
    let f = Fixture::new();
    let admitted = admit(&f);
    write_back(&f, &admitted, Tie::ThisRun);
    let setup = prepare(&f, &admitted.id);
    let resumed = f.action("candidate_resume", resume_input(&f, &admitted.id, &setup));
    assert_eq!(resumed["implement"], true);
    assert_eq!(resumed["repair"]["trigger"], "continuation");
    assert_eq!(
        task::get_task(f.runtime.stored(), &f.task)
            .unwrap()
            .crew
            .as_deref(),
        Some(REPLACEMENT),
        "reconciliation is in memory; the admitted crew stays on the task"
    );
    f.assert_original();
}

/// An operator pin after the write-back is a crew change, not admission bookkeeping.
pub(super) fn non_system_crew_change_after_write_back_refuses_task_meaning() {
    let f = Fixture::new();
    let admitted = admit(&f);
    write_back(&f, &admitted, Tie::ThisRun);
    task::update_task_as_human(
        &f.runtime,
        &f.task,
        TaskUpdateParams {
            crew: Some(admitted.from),
            ..Default::default()
        },
        "human".into(),
    )
    .unwrap();
    assert_refused(&f, &admitted.id);
}

/// A description edit after the reservation still changes the digest.
pub(super) fn description_change_after_write_back_refuses_task_meaning() {
    let f = Fixture::new();
    let admitted = admit(&f);
    write_back(&f, &admitted, Tie::ThisRun);
    task::update_task_with_identity(
        &f.runtime,
        &f.task,
        TaskUpdateParams {
            description: Some("Repair every compiler error".into()),
            ..Default::default()
        },
        Some("codex".into()),
        None,
    )
    .unwrap();
    assert_refused(&f, &admitted.id);
}

/// An acceptance-criterion edit after the reservation still changes the digest.
pub(super) fn acceptance_criterion_change_after_write_back_refuses_task_meaning() {
    let f = Fixture::new();
    let admitted = admit(&f);
    write_back(&f, &admitted, Tie::ThisRun);
    task::update_task_with_identity(
        &f.runtime,
        &f.task,
        TaskUpdateParams {
            acceptance_criteria: Some(vec!["Open a new PR".into()]),
            ..Default::default()
        },
        Some("codex".into()),
        None,
    )
    .unwrap();
    assert_refused(&f, &admitted.id);
}

/// A non-system `context_files` edit is not a host widening and still refuses.
pub(super) fn context_files_change_after_write_back_refuses_task_meaning() {
    let f = Fixture::new();
    let admitted = admit(&f);
    write_back(&f, &admitted, Tie::ThisRun);
    task::update_task_with_identity(
        &f.runtime,
        &f.task,
        TaskUpdateParams {
            context_files: Some(vec!["file:source.txt".into()]),
            ..Default::default()
        },
        Some("codex".into()),
        None,
    )
    .unwrap();
    assert_refused(&f, &admitted.id);
}

/// A system assignment before the reservation, or one whose crew this run did
/// not select, is not this admission's write-back. Each case would pass if
/// only the other guard existed.
pub(super) fn system_crew_assignment_outside_this_admission_refuses_task_meaning() {
    for tie in [Tie::BeforeReservation, Tie::OtherRun] {
        let f = Fixture::new();
        let admitted = admit(&f);
        write_back(&f, &admitted, tie);
        assert_refused(&f, &admitted.id);
    }
}

/// A task with no crew or source at reservation is assigned one by its own
/// admission. That write-back records known empty before fields, so it passes
/// `candidate_resume` and the task keeps the admitted crew and source.
pub(super) fn unset_crew_write_back_passes_candidate_resume() {
    let f = Fixture::new();
    let admitted = admit_with(&f, true);
    assert_eq!(admitted.from.as_deref(), Some("fixture"));
    let history = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
    let recorded = history
        .iter()
        .rev()
        .find(|entry| entry.event == CREW_ASSIGNED_EVENT)
        .and_then(RecordedCrewAssignment::from_entry)
        .expect("admission recorded its crew write-back");
    assert!(recorded.is_known(CrewAssignmentField::BeforeCrew));
    assert!(recorded.is_known(CrewAssignmentField::BeforeSource));
    assert_eq!(recorded.before, CrewAssignmentState::default());
    let setup = prepare(&f, &admitted.id);
    let resumed = f.action("candidate_resume", resume_input(&f, &admitted.id, &setup));
    assert_eq!(resumed["implement"], true);
    let task = task::get_task(f.runtime.stored(), &f.task).unwrap();
    assert_eq!(task.crew.as_deref(), Some("fixture"));
    assert_eq!(task.crew_source, admitted.from_source);
    assert!(task.crew_source.is_some());
    f.assert_original();
}

/// A task with no crew or source whose admission draws from a pool narrowed by
/// a live provider limit is assigned the available member with source
/// `redraw:provider_limit`. That write-back records known empty before fields
/// and no cause, so it passes `candidate_resume` and the task keeps the crew
/// and source.
pub(super) fn provider_limit_draw_from_unset_crew_passes_candidate_resume() {
    let f = Fixture::with_medium_pool();
    task::update_task_as_human(
        &f.runtime,
        &f.task,
        TaskUpdateParams {
            complexity: Some(TaskComplexity::Medium),
            ..Default::default()
        },
        "human".into(),
    )
    .unwrap();
    orbit_core::runtime::record_provider_limit(
        f.runtime.stored(),
        &ProviderLimitObservation {
            provider: "claude".into(),
            account: None,
            model: None,
            window: Some("five_hour".into()),
            exhausted: true,
            source: ProviderLimitSource::Event,
            resets_at: Some(Utc::now() + chrono::Duration::hours(2)),
            used_percent: Some(100.0),
            window_minutes: Some(300),
            gating: true,
            partial: false,
            observed_at: Utc::now(),
            run_id: None,
            crew: None,
            detail: String::new(),
        },
    )
    .unwrap();
    let admitted = admit_with(&f, true);
    assert_eq!(
        admitted.from.as_deref(),
        Some("open"),
        "the gated member is skipped"
    );
    let provider_limit = Some(CrewSource::Redraw(RedrawReason::ProviderLimit));
    assert_eq!(admitted.from_source, provider_limit);
    let history = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
    let recorded = history
        .iter()
        .rev()
        .find(|entry| entry.event == CREW_ASSIGNED_EVENT)
        .and_then(RecordedCrewAssignment::from_entry)
        .expect("admission recorded its crew write-back");
    assert!(recorded.is_known(CrewAssignmentField::BeforeCrew));
    assert!(recorded.is_known(CrewAssignmentField::BeforeSource));
    assert_eq!(recorded.before, CrewAssignmentState::default());
    assert_eq!(
        recorded.after,
        CrewAssignmentState::new(Some("open".into()), provider_limit.clone())
    );
    assert_eq!(recorded.cause, None);
    let setup = prepare(&f, &admitted.id);
    let resumed = f.action("candidate_resume", resume_input(&f, &admitted.id, &setup));
    assert_eq!(resumed["implement"], true);
    let task = task::get_task(f.runtime.stored(), &f.task).unwrap();
    assert_eq!(task.crew.as_deref(), Some("open"));
    assert_eq!(task.crew_source, provider_limit);
    f.assert_original();
}

/// A write-back whose before crew was never recorded cannot be told from a
/// changed task, so it still refuses.
pub(super) fn unknown_before_crew_write_back_refuses_task_meaning() {
    let f = Fixture::new();
    let admitted = admit(&f);
    write_back(&f, &admitted, Tie::UnknownBeforeCrew);
    assert_refused(&f, &admitted.id);
    let task = task::get_task(f.runtime.stored(), &f.task).unwrap();
    assert_eq!(task.crew.as_deref(), Some(REPLACEMENT));
    assert_eq!(
        task.crew_source,
        Some(CrewSource::Redraw(RedrawReason::ProviderLimit))
    );
}
