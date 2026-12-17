//! Admission crew redraws after a final-recovery requeue preserved a publication.

use orbit_core::app::task;
use orbit_core::app::task::TaskUpdateParams;
use orbit_store::contract::{TaskDocumentUpdateParams, TaskHistoryUpdateParams};
use orbit_store::maintenance::task_registry::{TaskRegistryStore, task_registry_path};
use orbit_types::task::{
    CREW_ASSIGNED_EVENT, CrewAssignmentCause, CrewAssignmentField, CrewAssignmentState, CrewSource,
    RecordedCrewAssignment, RedrawReason, TaskComplexity, TaskDecision, TaskEnvelopeV2,
    TaskHistoryEntry,
};

use super::published_owner::{checkpoint, next, publication, requeue, save_run};
use super::*;

const REFUSAL: &str = "published source is live, discarded, changed, or lacks an applied requeue";

/// The crew a provider-limit admission write-back leaves. It is not a
/// configured fixture crew: the document store writes it, the same way the
/// production write-back does.
const REPLACEMENT: &str = "terra";

/// How a fixture redraw records its `crew_redrawn` entry.
#[derive(Clone, Copy)]
enum Recorded {
    /// The note alone, as entries written before the typed decision.
    LegacyNote,
    /// The note beside its typed crew-assignment decision.
    Typed,
}

/// Record the durable shape a usage-pressure admission redraw writes
/// [ORB-17770]: the crew moves under its unchanged automatic source, beside a
/// system `crew_redrawn` entry naming both crews.
fn redraw_crew(f: &Fixture, to: &str, recorded: Recorded) {
    let task = task::get_task(f.runtime.stored(), &f.task).unwrap();
    let from = task.crew.clone().expect("an assigned crew");
    let source = task.crew_source.clone().expect("an automatic crew source");
    let stores = f.runtime.stored().stores();
    stores
        .task_documents()
        .update_task_document(
            &f.task,
            TaskDocumentUpdateParams {
                actor: "system".into(),
                crew: Some(Some(to.into())),
                crew_source: Some(Some(source.clone())),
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
                append_history: vec![TaskHistoryEntry {
                    actor: None,
                    at: Utc::now(),
                    by: "system".into(),
                    event: "crew_redrawn".into(),
                    note: Some(format!(
                        "crew redrawn from {source} (`{from}`) to {source} (`{to}`) at admission \
                         under usage pressure: `{from}` ×8 (weekly usage), `{to}` ×1 (no live weekly usage)"
                    )),
                    from_status: None,
                    to_status: None,
                    operation_id: None,
                    decision: match recorded {
                        Recorded::LegacyNote => None,
                        Recorded::Typed => Some(TaskDecision::CrewAssignment(
                            RecordedCrewAssignment::new(
                                CrewAssignmentState::new(Some(from.clone()), Some(source.clone())),
                                CrewAssignmentState::new(Some(to.into()), Some(source.clone())),
                            ),
                        )),
                    },
                    surface: None,
                    caller: None,
                }],
                ..Default::default()
            },
        )
        .unwrap();
}

fn resume(f: &Fixture) -> (orbit_types::workflow::JobRun, Value, Result<Value, String>) {
    let (run, setup) = next(f);
    let resumed = execute_deterministic_action(
        &orbit_core::test_support::EngineHost::new(&f.runtime),
        "candidate_resume",
        &json!({}),
        &json!({"job_run_id":run.run_id,"task_ids":[f.task],"workspace_path":setup["workspace_path"],"base_sha":setup["base_sha"]}),
        false,
        &HashMap::new(),
        None,
    )
    .map_err(|error| error.to_string());
    (run, setup, resumed)
}

/// F2026-10-594: admission redrew the crew of a requeued published task twice,
/// and the next run could not adopt the reviewed, CI-green publication. The
/// older redraw is a legacy note-only entry and the newer one carries the
/// typed decision, so the undo walk reads both shapes.
pub(super) fn system_crew_redraws_keep_the_preserved_publication_adoptable() {
    let mut f = Fixture::new();
    publication(&mut f);
    requeue(&mut f);
    let preserved = task::get_task(f.runtime.stored(), &f.task).unwrap();
    redraw_crew(&f, "sol", Recorded::LegacyNote);
    redraw_crew(&f, "sonnet", Recorded::Typed);
    let redrawn = task::get_task(f.runtime.stored(), &f.task).unwrap();
    assert_eq!(redrawn.crew.as_deref(), Some("sonnet"));
    assert_eq!(redrawn.crew_source, preserved.crew_source);

    let (run, setup, resumed) = resume(&f);
    let resumed = resumed.unwrap_or_else(|error| panic!("adoption after redraws: {error}"));
    assert_eq!(resumed["outcome"], "resumed_carried");
    assert_eq!(resumed["implement"], false);
    assert_eq!(resumed["source_run_id"], f.source.run_id);
    assert_eq!(resumed["reused_branch"], f.branch);
    assert_eq!(resumed["prior_pull_request"], "17");

    // The adopted binding stays the run's publication authority downstream.
    checkpoint(&f, &run.run_id, 6, "resume_candidate", resumed);
    let checkout = PathBuf::from(setup["workspace_path"].as_str().unwrap());
    let commit = f.action("git_commit", json!({"job_run_id":run.run_id,"scope":"all","workspace_path":checkout,"base_sha":setup["base_sha"],"base_ref":setup["base_ref"]}));
    assert_eq!(commit["committed"], true);
    let pushed = f.action("git_push", json!({"job_run_id":run.run_id,"workspace_path":checkout,"branch":f.branch,"base":"main","base_ref":setup["base_ref"]}));
    assert_eq!(pushed["remote_sha_before"], f.head);
}

/// A crew redraw never masks another identity change, liveness or discard:
/// each still refuses adoption with the existing refusal.
pub(super) fn crew_redraws_keep_every_other_adoption_refusal() {
    for case in [
        "title",
        "description",
        "acceptance_criteria",
        "required_tools",
        "complexity",
        "operator_crew",
        "redraw_after_operator_crew",
        "discarded",
        "live",
    ] {
        let mut f = Fixture::new();
        publication(&mut f);
        requeue(&mut f);
        redraw_crew(&f, "sol", Recorded::LegacyNote);
        let human = |params: TaskUpdateParams| {
            task::update_task_as_human(&f.runtime, &f.task, params, "human".into())
                .unwrap_or_else(|error| panic!("{case}: {error}"));
        };
        match case {
            "title" => human(TaskUpdateParams {
                title: Some("Published repair, renamed".into()),
                ..Default::default()
            }),
            "description" => human(TaskUpdateParams {
                description: Some("Repair every compiler error".into()),
                ..Default::default()
            }),
            "acceptance_criteria" => human(TaskUpdateParams {
                acceptance_criteria: Some(vec!["Open a new PR".into()]),
                ..Default::default()
            }),
            // No update surface changes required tools; persisted state can.
            "required_tools" => {
                let registry =
                    TaskRegistryStore::open(&task_registry_path(&f.runtime.base().global_root()))
                        .unwrap();
                let path = registry
                    .find_task_binding(&f.task)
                    .unwrap()
                    .unwrap()
                    .canonical_path
                    .join("task.yaml");
                let mut envelope: TaskEnvelopeV2 =
                    serde_yaml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
                envelope.required_tools = vec!["orbit.task.add".into()];
                std::fs::write(&path, serde_yaml::to_string(&envelope).unwrap()).unwrap();
                assert_eq!(
                    task::get_task(f.runtime.stored(), &f.task)
                        .unwrap()
                        .required_tools,
                    vec!["orbit.task.add".to_string()]
                );
            }
            "complexity" => {
                let current = task::get_task(f.runtime.stored(), &f.task)
                    .unwrap()
                    .complexity;
                human(TaskUpdateParams {
                    complexity: Some(if current == Some(TaskComplexity::Hard) {
                        TaskComplexity::Low
                    } else {
                        TaskComplexity::Hard
                    }),
                    ..Default::default()
                });
            }
            // The operator restores the preserved crew name, but as an
            // explicit choice rather than the automatic draw.
            "operator_crew" => human(TaskUpdateParams {
                crew: Some(Some("fixture".into())),
                ..Default::default()
            }),
            // A redraw recorded over a crew the operator chose undoes only
            // to that choice, never past it to the preserved crew.
            "redraw_after_operator_crew" => {
                human(TaskUpdateParams {
                    crew: Some(Some("fixture".into())),
                    ..Default::default()
                });
                redraw_crew(&f, "sonnet", Recorded::Typed);
            }
            "discarded" => human(TaskUpdateParams {
                discard_candidate: true,
                ..Default::default()
            }),
            "live" => {
                f.source.pid = Some(std::process::id());
                save_run(&f, &f.source);
            }
            _ => unreachable!(),
        }
        let (_, setup, resumed) = resume(&f);
        let error = resumed.expect_err(case);
        assert!(error.contains(REFUSAL), "{case}: {error}");
        assert_eq!(
            git(
                &PathBuf::from(setup["workspace_path"].as_str().unwrap()),
                &["status", "--porcelain"]
            ),
            "",
            "{case}: refusal occurs before replacement implementation"
        );
    }
}

/// Record the durable shape `write_task_crew` writes when a static draw
/// replaces an exhausted pool crew: system `crew_assigned`, after source
/// `redraw:provider_limit`, no assignment cause, known before fields.
pub(super) fn write_provider_limit_crew(f: &Fixture) {
    assign_system_crew(
        f,
        CrewSource::Redraw(RedrawReason::ProviderLimit),
        None,
        true,
    );
}

/// Record a system `crew_assigned` to [`REPLACEMENT`]. `known_before` false
/// leaves the before crew unrecorded, which the publication walk refuses.
fn assign_system_crew(
    f: &Fixture,
    after_source: CrewSource,
    cause: Option<CrewAssignmentCause>,
    known_before: bool,
) {
    assign_system_crew_to(f, after_source, cause, known_before, REPLACEMENT);
}

pub(super) fn assign_system_crew_to(
    f: &Fixture,
    after_source: CrewSource,
    cause: Option<CrewAssignmentCause>,
    known_before: bool,
    to: &str,
) {
    let task = task::get_task(f.runtime.stored(), &f.task).unwrap();
    let from = task.crew.clone().expect("an assigned crew");
    let mut recorded = RecordedCrewAssignment::new(
        CrewAssignmentState::new(Some(from.clone()), task.crew_source.clone()),
        CrewAssignmentState::new(Some(to.into()), Some(after_source.clone())),
    );
    if let Some(cause) = cause {
        recorded = recorded.with_cause(cause);
    }
    if !known_before {
        recorded.unknown.push(CrewAssignmentField::BeforeCrew);
    }
    let note = format!("crew changed from `{from}` to `{to}` at admission ({after_source})");
    let stores = f.runtime.stored().stores();
    stores
        .task_documents()
        .update_task_document(
            &f.task,
            TaskDocumentUpdateParams {
                actor: "system".into(),
                crew: Some(Some(to.into())),
                crew_source: Some(Some(after_source)),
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
                    TaskHistoryEntry::new(Utc::now(), "system", CREW_ASSIGNED_EVENT)
                        .with_note(Some(note))
                        .with_decision(Some(TaskDecision::CrewAssignment(recorded))),
                ],
                ..Default::default()
            },
        )
        .unwrap();
}

/// A successor whose own provider-limit admission wrote another crew still
/// adopts the preserved branch and pull request, then continues that branch.
pub(super) fn provider_limit_write_back_keeps_the_preserved_publication_adoptable() {
    for source in [
        CrewSource::Redraw(RedrawReason::Pool),
        CrewSource::Redraw(RedrawReason::ProviderHold),
        CrewSource::Redraw(RedrawReason::Allowlist),
        CrewSource::Redraw(RedrawReason::UsagePressure),
        CrewSource::Experiment {
            experiment: "trial".into(),
            arm: "candidate".into(),
        },
    ] {
        let mut f = Fixture::new();
        publication(&mut f);
        requeue(&mut f);
        // A prior provider-limit write-back may itself need to be undone.
        write_provider_limit_crew(&f);
        redraw_crew(&f, "sol", Recorded::Typed);
        assign_system_crew(&f, source.clone(), None, true);
        let (_, _, resumed) = resume(&f);
        let resumed = resumed.unwrap_or_else(|error| panic!("{source}: {error}"));
        assert_eq!(resumed["outcome"], "resumed_carried", "{source}");
        assert_eq!(resumed["source_run_id"], f.source.run_id, "{source}");
        assert_eq!(resumed["reused_branch"], f.branch, "{source}");
        assert_eq!(resumed["prior_pull_request"], "17", "{source}");
    }
    let mut f = Fixture::new();
    publication(&mut f);
    requeue(&mut f);
    let preserved = task::get_task(f.runtime.stored(), &f.task).unwrap();
    write_provider_limit_crew(&f);
    let written = task::get_task(f.runtime.stored(), &f.task).unwrap();
    assert_eq!(written.crew.as_deref(), Some(REPLACEMENT));
    assert_eq!(
        written.crew_source,
        Some(CrewSource::Redraw(RedrawReason::ProviderLimit))
    );
    assert_ne!(written.crew_source, preserved.crew_source);

    let (run, setup, resumed) = resume(&f);
    let resumed = resumed.unwrap_or_else(|error| panic!("adoption after write-back: {error}"));
    assert_eq!(resumed["outcome"], "resumed_carried");
    assert_eq!(resumed["implement"], false);
    assert_eq!(resumed["source_run_id"], f.source.run_id);
    assert_eq!(resumed["reused_branch"], f.branch);
    assert_eq!(resumed["prior_pull_request"], "17");
    assert_eq!(
        task::get_task(f.runtime.stored(), &f.task)
            .unwrap()
            .crew
            .as_deref(),
        Some(REPLACEMENT),
        "reconciliation is in memory; the admitted crew stays on the task"
    );

    checkpoint(&f, &run.run_id, 6, "resume_candidate", resumed);
    let checkout = PathBuf::from(setup["workspace_path"].as_str().unwrap());
    let commit = f.action(
        "git_commit",
        json!({
            "job_run_id": run.run_id,
            "scope": "all",
            "workspace_path": checkout,
            "base_sha": setup["base_sha"],
            "base_ref": setup["base_ref"]
        }),
    );
    assert_eq!(commit["committed"], true);
    let pushed = f.action(
        "git_push",
        json!({
            "job_run_id": run.run_id,
            "workspace_path": checkout,
            "branch": f.branch,
            "base": "main",
            "base_ref": setup["base_ref"]
        }),
    );
    assert_eq!(pushed["remote_sha_before"], f.head);
}

/// A provider-limit write-back does not mask another crew assignment or a
/// meaning change. Each still refuses adoption with the existing refusal.
pub(super) fn provider_limit_write_back_refuses_unrelated_crew_and_meaning_changes() {
    for case in [
        "title",
        "operator_crew",
        "run_crew",
        "caused_reassignment",
        "unknown_before",
    ] {
        let mut f = Fixture::new();
        publication(&mut f);
        requeue(&mut f);
        match case {
            "title" => {
                write_provider_limit_crew(&f);
                task::update_task_as_human(
                    &f.runtime,
                    &f.task,
                    TaskUpdateParams {
                        title: Some("Published repair, renamed".into()),
                        ..Default::default()
                    },
                    "human".into(),
                )
                .unwrap_or_else(|error| panic!("{case}: {error}"));
            }
            "operator_crew" => {
                write_provider_limit_crew(&f);
                task::update_task_as_human(
                    &f.runtime,
                    &f.task,
                    TaskUpdateParams {
                        crew: Some(Some("fixture".into())),
                        ..Default::default()
                    },
                    "human".into(),
                )
                .unwrap_or_else(|error| panic!("{case}: {error}"));
            }
            "run_crew" => {
                assign_system_crew(&f, CrewSource::Redraw(RedrawReason::RunCrew), None, true)
            }
            "caused_reassignment" => {
                let complexity = task::get_task(f.runtime.stored(), &f.task)
                    .unwrap()
                    .complexity
                    .expect("an assessed complexity");
                assign_system_crew(
                    &f,
                    CrewSource::Pool(complexity),
                    Some(CrewAssignmentCause::ProviderLimitReassignment),
                    true,
                );
            }
            "unknown_before" => assign_system_crew(
                &f,
                CrewSource::Redraw(RedrawReason::ProviderLimit),
                None,
                false,
            ),
            _ => unreachable!(),
        }
        let (_, setup, resumed) = resume(&f);
        let error = resumed.expect_err(case);
        assert!(error.contains(REFUSAL), "{case}: {error}");
        assert_eq!(
            git(
                &PathBuf::from(setup["workspace_path"].as_str().unwrap()),
                &["status", "--porcelain"]
            ),
            "",
            "{case}: refusal occurs before replacement implementation"
        );
    }
}
