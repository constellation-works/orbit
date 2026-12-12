//! Core owns the assignment's status across a mandate's life: `in-progress`
//! while active, `review` on a `handoff` checkpoint or a stop, whatever status
//! the assignment was left in.

use orbit_core::app::resident;
use orbit_core::app::task;

use super::*;

fn status(fx: &Fixture, id: &str) -> TaskStatus {
    task::get_task(fx.runtime.stored(), id).unwrap().status
}

fn stop(fx: &Fixture, id: &str) -> Value {
    call(
        &fx.runtime,
        "orbit.resident.control",
        json!({"task_id": id, "action": "stop", "reason": "Enough for now"}),
        McpCapability::Operator,
    )
    .unwrap()
}

#[test]
fn attaching_a_valid_mandate_activates_a_proposed_assignment() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::assignment_lifecycle::attaching_a_valid_mandate_activates_a_proposed_assignment",
    ) {
        return;
    }
    let fx = fixture();
    let attach = |id: &str, body: &str| {
        let scratch = fx.repo.join(".orbit/tmp");
        std::fs::create_dir_all(&scratch).unwrap();
        let source = scratch.join("mandate.json");
        std::fs::write(&source, body).unwrap();
        call(
            &fx.runtime,
            "orbit.task.artifact.put",
            json!({"id": id, "path": "resident/mandate.json",
                   "source_path": source.display().to_string()}),
            McpCapability::Operator,
        )
        .unwrap()
    };
    let assignment = || {
        task::add_task(
            fx.runtime.run(),
            TaskAddParams {
                title: "[resident]: scribe - sol".into(),
                tags: vec!["resident".into()],
                crew: Some("other".into()),
                ..Default::default()
            },
        )
        .unwrap()
        .id
        .to_string()
    };

    let invalid = assignment();
    attach(&invalid, "{\"schema\": \"resident.mandate/v1\"}");
    assert_eq!(status(&fx, &invalid), TaskStatus::Proposed);

    let valid = assignment();
    let body = json!({
        "schema": "resident.mandate/v1",
        "goal": "Deliver scribe",
        "exit_criteria": ["Every scribe task is done"],
        "workspaces": [fx.runtime.workspace_id().unwrap()],
        "watch": {"tasks": [], "tags": ["scribe"]},
        "crew": "sol",
        "cadence": {"floor_minutes": 10, "heartbeat_minutes": 120}
    });
    let written = attach(&valid, &body.to_string());
    assert_eq!(status(&fx, &valid), TaskStatus::InProgress, "{written}");
    assert_eq!(
        task::get_task(fx.runtime.stored(), &valid)
            .unwrap()
            .crew
            .as_deref(),
        Some("sol")
    );
    let mut edited = body.clone();
    edited["crew"] = json!("other");
    attach(&valid, &edited.to_string());
    assert_eq!(
        task::get_task(fx.runtime.stored(), &valid)
            .unwrap()
            .crew
            .as_deref(),
        Some("other")
    );
}

#[test]
fn a_cycle_activates_an_assignment_attached_before_core_owned_its_status() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::assignment_lifecycle::a_cycle_activates_an_assignment_attached_before_core_owned_its_status",
    ) {
        return;
    }
    let fx = fixture();
    let watched = fx.task("Watched work");
    let mandate = fx.mandate(&watched);
    assert_eq!(status(&fx, &mandate), TaskStatus::Proposed);
    fx.complete_cycle(&mandate, "legacy-proposed");
    assert_eq!(status(&fx, &mandate), TaskStatus::InProgress);
}

#[test]
fn a_handoff_checkpoint_moves_the_assignment_to_review_and_ends_the_cycles() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::assignment_lifecycle::a_handoff_checkpoint_moves_the_assignment_to_review_and_ends_the_cycles",
    ) {
        return;
    }
    let fx = fixture();
    let watched = fx.task("Watched work");
    let mandate = fx.mandate(&watched);
    fx.grant(&mandate, &["dispatch"]);
    let run = fx.cycle_run(&mandate, "handoff-cycle");
    let brief = resident::begin_resident_cycle(fx.runtime.run(), &run, Utc::now()).unwrap();
    assert_eq!(brief["cycle_count"], 1, "{brief}");
    let status_post = fx
        .as_cycle_agent(&run, || {
            fx.agent_call(
                "orbit.notice.post",
                json!({
                    "kind": "info",
                    "title": "Watching work",
                    "dedupe_key": orbit_types::record::resident_status_notice_key(&mandate),
                }),
            )
        })
        .unwrap();

    // The agent cannot make the move itself, and the refusal names the route.
    let refused = fx
        .as_cycle_agent(&run, || {
            call(
                &fx.runtime,
                "orbit.task.update",
                json!({"id": mandate, "status": "review"}),
                McpCapability::Operator,
            )
        })
        .unwrap_err();
    assert!(
        refused.contains("resident_handoff_by_checkpoint"),
        "{refused}"
    );

    fx.checkpoint_with_outcome(&brief, &run, "handoff");
    let finished = resident::finish_resident_cycle(fx.runtime.run(), &run).unwrap();
    assert_eq!(finished["handoff"], "review", "{finished}");
    fx.stop_run(&run, JobRunState::Success);
    let task = task::get_task(fx.runtime.stored(), &mandate).unwrap();
    assert_eq!(task.status, TaskStatus::Review);
    assert!(
        task.execution_summary.contains("Nothing to do yet."),
        "the summary comes from the checkpoint: {}",
        task.execution_summary
    );
    assert_eq!(
        resident::show_resident_mandate(fx.runtime.run(), &mandate).unwrap()["state"],
        "handed_off"
    );
    let status_notice = call(
        &fx.runtime,
        "orbit.notice.show",
        json!({"id": status_post["notice"]["id"]}),
        McpCapability::Operator,
    )
    .unwrap();
    assert_eq!(
        status_notice["notice"]["status"], "closed",
        "{status_notice}"
    );
    assert_eq!(
        status_notice["notice"]["closed"]["cause"], "resident_mandate_ended",
        "{status_notice}"
    );

    // Nothing is due and no further cycle starts, even past its heartbeat.
    let later = Utc::now() + Duration::hours(3);
    assert!(fx.due_mandates(later).is_empty());
    let next = fx.cycle_run(&mandate, "after-handoff");
    let skipped = resident::begin_resident_cycle(fx.runtime.run(), &next, later).unwrap();
    assert_eq!(skipped["cycle_count"], 0, "{skipped}");
    assert_eq!(skipped["skip_reason"], "mandate_not_active", "{skipped}");
    fx.stop_run(&next, JobRunState::Success);

    // Reopening resumes the mandate instead of handing it off again.
    task::update_task_as_human(
        fx.runtime.run(),
        &mandate,
        TaskUpdateParams {
            status: Some(TaskStatus::InProgress),
            ..Default::default()
        },
        "human:daniel".into(),
    )
    .unwrap();
    let reopened = fx.cycle_run(&mandate, "after-reopen");
    let resumed = resident::begin_resident_cycle(fx.runtime.run(), &reopened, later).unwrap();
    assert_eq!(resumed["cycle_count"], 1, "{resumed}");
}

#[test]
fn a_handoff_whose_finalize_never_ran_settles_instead_of_starting_a_cycle() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::assignment_lifecycle::a_handoff_whose_finalize_never_ran_settles_instead_of_starting_a_cycle",
    ) {
        return;
    }
    let fx = fixture();
    let watched = fx.task("Watched work");
    let mandate = fx.mandate(&watched);
    let run = fx.cycle_run(&mandate, "handoff-then-killed");
    let brief = resident::begin_resident_cycle(fx.runtime.run(), &run, Utc::now()).unwrap();
    fx.checkpoint_with_outcome(&brief, &run, "handoff");
    fx.stop_run(&run, JobRunState::Failed);

    let recovery = fx.cycle_run(&mandate, "handoff-recovery");
    let settled = resident::begin_resident_cycle(
        fx.runtime.run(),
        &recovery,
        Utc::now() + Duration::minutes(11),
    )
    .unwrap();
    assert_eq!(settled["cycle_count"], 0, "{settled}");
    assert_eq!(settled["handoff"], "review", "{settled}");
    assert_eq!(status(&fx, &mandate), TaskStatus::Review);
    let shown = resident::show_resident_mandate(fx.runtime.run(), &mandate).unwrap();
    assert!(shown["live_cycle"].is_null(), "{shown}");
}

#[test]
fn a_stop_settles_an_assignment_from_any_open_status() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::assignment_lifecycle::a_stop_settles_an_assignment_from_any_open_status",
    ) {
        return;
    }
    let fx = fixture();
    let watched = fx.task("Watched work");
    let mandate = fx.mandate(&watched);
    assert_eq!(status(&fx, &mandate), TaskStatus::Proposed);
    let stopped = stop(&fx, &mandate);
    assert_eq!(stopped["handoff"], "review", "{stopped}");
    assert_eq!(status(&fx, &mandate), TaskStatus::Review);

    let blocked = fx.mandate(&watched);
    task::update_task_as_human(
        fx.runtime.run(),
        &blocked,
        TaskUpdateParams {
            status: Some(TaskStatus::Blocked),
            ..Default::default()
        },
        "human:daniel".into(),
    )
    .unwrap();
    assert_eq!(stop(&fx, &blocked)["handoff"], "review");
    assert_eq!(status(&fx, &blocked), TaskStatus::Review);
}

#[test]
fn stopping_a_resident_closes_its_status_notice_and_keeps_task_warnings_open() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::assignment_lifecycle::stopping_a_resident_closes_its_status_notice_and_keeps_task_warnings_open",
    ) {
        return;
    }
    let fx = fixture();
    let (watched, mandate) = fx.watched_mandate("Resident stop notices");
    fx.grant(&mandate, &["dispatch"]);
    let run = fx.cycle_run(&mandate, "stop-notice-close");
    let brief = fx.begin_cycle(&run, Utc::now());
    let status_post = fx
        .as_cycle_agent(&run, || {
            fx.agent_call(
                "orbit.notice.post",
                json!({
                    "kind": "info",
                    "title": "Watching work",
                    "dedupe_key": orbit_types::record::resident_status_notice_key(&mandate),
                }),
            )
        })
        .unwrap();
    let warning_post = fx
        .as_cycle_agent(&run, || {
            fx.agent_call(
                "orbit.notice.post",
                json!({
                    "kind": "warn",
                    "title": "Waiting on watched task",
                    "dedupe_key": format!(
                        "{}watched-task",
                        orbit_types::record::resident_notice_key_prefix(&mandate)
                    ),
                    "linked_task": watched,
                }),
            )
        })
        .unwrap();
    fx.checkpoint(&brief, &run);
    let stopped = stop(&fx, &mandate);
    assert_eq!(stopped["handoff"], "cycle_live", "{stopped}");
    assert_eq!(status(&fx, &mandate), TaskStatus::InProgress);
    for (post, expected) in [(&status_post, "closed"), (&warning_post, "open")] {
        let shown = call(
            &fx.runtime,
            "orbit.notice.show",
            json!({"id": post["notice"]["id"]}),
            McpCapability::Operator,
        )
        .unwrap();
        assert_eq!(shown["notice"]["status"], expected, "{shown}");
        if expected == "closed" {
            assert_eq!(
                shown["notice"]["closed"]["cause"], "resident_mandate_ended",
                "{shown}"
            );
        }
    }
    fx.finish_cycle(&run);
    assert_eq!(status(&fx, &mandate), TaskStatus::Review);
}
