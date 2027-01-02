//! ORB-25105: a mandate with an empty watch list cycled at its floor on a
//! busy workspace, because any change to a task it had acted on (or any
//! notice) moved its wake digest. It now wakes only when an item it acts on
//! changes state, honours its checkpoint's planned next wake between the
//! floor and the heartbeat, and a mandate without a floor gets its heartbeat.

use orbit_core::app::resident;
use orbit_core::app::task;

use super::*;

/// A mandate with an empty watch list and the given cadence document.
fn unwatched_mandate(fx: &Fixture, cadence: Value) -> String {
    let id = fx.add_task(TaskAddParams {
        title: "[orchestration]: keep the workspace healthy - sol".into(),
        tags: vec!["resident".into()],
        ..Default::default()
    });
    let body = json!({
        "schema": "resident.mandate/v1",
        "goal": "Keep the workspace's delivery moving",
        "exit_criteria": ["The operator ends the mandate"],
        "workspaces": [fx.runtime.base().workspace_id().unwrap()],
        "crew": "sol",
        "cadence": cadence
    });
    fx.update_task(
        &id,
        TaskUpdateParams {
            upsert_artifacts: vec![TaskArtifact::from_text(
                "resident/mandate.json",
                body.to_string(),
            )],
            ..Default::default()
        },
    );
    id
}

/// One cycle that comments on `subject` (so the task becomes one it acted
/// on) and plans its next wake at `not_before`.
fn acting_cycle(fx: &Fixture, mandate: &str, key: &str, subject: &str, not_before: DateTime<Utc>) {
    let run = fx.cycle_run(mandate, key);
    let brief = fx.begin_cycle(&run, Utc::now());
    assert_eq!(brief["cycle_count"], 1, "{brief}");
    fx.append_history(
        mandate,
        "resident_model_launched",
        brief["cycle"].as_str().unwrap().into(),
    );
    fx.as_cycle_agent(&run, || {
        fx.agent_call(
            "orbit.task.update",
            json!({"id": subject, "comment": "Checked its run.", "model": "codex"}),
        )
        .unwrap();
    });
    let row = fx.latest_action_row(mandate, brief["cycle"].as_str().unwrap());
    fx.write_checkpoint(
        &brief,
        &run,
        json!({
            "actions": [{"key": row.key, "kind": row.tool, "subject": subject,
                         "result": "ok", "ref": null}],
            "next_wake": {"reason": "planned", "not_before": not_before},
            "outcome": "progress"
        }),
    );
    fx.finish_cycle(&run);
}

/// Drain churn on `task`: a description edit per round.
fn churn(fx: &Fixture, task: &str, round: usize) {
    fx.update_task(
        task,
        TaskUpdateParams {
            description: Some(format!("Run attempt {round} retried.")),
            ..Default::default()
        },
    );
}

#[test]
fn an_unwatched_mandate_ignores_churn_and_cycles_at_its_heartbeat() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::wake_scope::an_unwatched_mandate_ignores_churn_and_cycles_at_its_heartbeat",
    ) {
        return;
    }
    let fx = fixture();
    let subject = fx.task("Repair the flaky export test");
    let mandate = unwatched_mandate(&fx, json!({"floor_minutes": 5, "heartbeat_minutes": 20}));
    let now = Utc::now();
    acting_cycle(
        &fx,
        &mandate,
        "resident-cycle-1",
        &subject,
        now + Duration::hours(2),
    );

    // A busy workspace: the task it acted on is moved to backlog and then has
    // its description edited each minute, and an info notice is posted. None
    // of it is a state the mandate acts on, so the 5-minute floor never
    // becomes the interval.
    fx.update_task(
        &subject,
        TaskUpdateParams {
            status: Some(TaskStatus::Backlog),
            ..Default::default()
        },
    );
    fx.operator_call(
        "orbit.notice.post",
        json!({"kind": "info", "title": "Drain running", "expires_in_hours": 1}),
    );
    for minute in 1..20 {
        churn(&fx, &subject, minute);
        assert!(
            !fx.due_mandates(now + Duration::minutes(minute as i64 + 1))
                .contains(&mandate),
            "ORB-25105: churn woke the mandate at +{}m",
            minute + 1
        );
    }
    // The planned wake two hours out is clamped to the 20-minute heartbeat:
    // at most three cycles an hour without a qualifying change.
    assert!(
        fx.due_mandates(now + Duration::minutes(21))
            .contains(&mandate),
        "the heartbeat makes it due"
    );

    // A qualifying change on the same task (it blocks) wakes it once the
    // floor allows, before the heartbeat.
    let blocked = unwatched_mandate(&fx, json!({"floor_minutes": 5, "heartbeat_minutes": 20}));
    let other = fx.task("Land the export PR");
    acting_cycle(
        &fx,
        &blocked,
        "resident-cycle-blocked",
        &other,
        now + Duration::hours(2),
    );
    assert!(
        !fx.due_mandates(now + Duration::minutes(6))
            .contains(&blocked)
    );
    fx.update_task(
        &other,
        TaskUpdateParams {
            status: Some(TaskStatus::Blocked),
            ..Default::default()
        },
    );
    assert!(
        fx.due_mandates(now + Duration::minutes(6))
            .contains(&blocked),
        "a task it acted on blocking wakes it"
    );
}

#[test]
fn a_checkpoints_next_wake_is_honoured_between_floor_and_heartbeat() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::wake_scope::a_checkpoints_next_wake_is_honoured_between_floor_and_heartbeat",
    ) {
        return;
    }
    let fx = fixture();
    let subject = fx.task("Watch the nightly run");
    let now = Utc::now();
    let cadence = json!({"floor_minutes": 5, "heartbeat_minutes": 20});

    // Planned 12 minutes out: not due before, due after.
    let planned = unwatched_mandate(&fx, cadence.clone());
    acting_cycle(
        &fx,
        &planned,
        "resident-cycle-planned",
        &subject,
        now + Duration::minutes(12),
    );
    assert!(
        !fx.due_mandates(now + Duration::minutes(11))
            .contains(&planned)
    );
    assert!(
        fx.due_mandates(now + Duration::minutes(13))
            .contains(&planned),
        "the planned wake makes it due before the heartbeat"
    );

    // Planned sooner than the floor: the floor holds it.
    let eager = unwatched_mandate(&fx, cadence);
    acting_cycle(
        &fx,
        &eager,
        "resident-cycle-eager",
        &subject,
        now + Duration::minutes(1),
    );
    assert!(!fx.due_mandates(now + Duration::minutes(4)).contains(&eager));
    assert!(
        fx.due_mandates(now + Duration::minutes(6)).contains(&eager),
        "a wake planned before the floor fires at the floor"
    );
}

#[test]
fn a_mandate_without_a_floor_gets_its_heartbeat_as_floor() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::wake_scope::a_mandate_without_a_floor_gets_its_heartbeat_as_floor",
    ) {
        return;
    }
    let fx = fixture();
    let mandate = unwatched_mandate(&fx, json!({"heartbeat_minutes": 20}));
    let shown = resident::show_resident_mandate(&fx.runtime, &mandate).unwrap();
    assert_eq!(shown["state"], "active", "{shown}");
    assert_eq!(
        shown["mandate"]["cadence"],
        json!({"floor_minutes": 20, "heartbeat_minutes": 20}),
        "{shown}"
    );

    // A qualifying change soon after a cycle waits for the 20-minute floor.
    let subject = fx.task("Ship the release notes");
    let now = Utc::now();
    acting_cycle(
        &fx,
        &mandate,
        "resident-cycle-1",
        &subject,
        now + Duration::minutes(5),
    );
    fx.update_task(
        &subject,
        TaskUpdateParams {
            status: Some(TaskStatus::Blocked),
            ..Default::default()
        },
    );
    assert!(
        !fx.would_fire(now + Duration::minutes(10)),
        "the floor equals the heartbeat"
    );
    assert!(fx.would_fire(now + Duration::minutes(21)));
}

#[test]
fn heartbeat_skips_unchanged_but_runs_when_watched_state_changes() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::wake_scope::heartbeat_skips_unchanged_but_runs_when_watched_state_changes",
    ) {
        return;
    }
    let fx = fixture();
    let (watched, mandate) = fx.watched_mandate("Heartbeat subject");
    let acted = fx.add_task(TaskAddParams {
        title: "Decide the next step".into(),
        description: "An acted-on subject".into(),
        acceptance_criteria: vec!["Decided".into()],
        crew: Some("dk".into()),
        ..Default::default()
    });
    let now = Utc::now();
    let first = fx.cycle_run(&mandate, "heartbeat-first");
    let brief = fx.begin_cycle(&first, now);
    fx.as_cycle_agent(&first, || {
        fx.agent_call(
            "orbit.task.update",
            json!({"id": acted, "comment": "Reviewed.", "model": "codex"}),
        )
        .unwrap();
    });
    let row = fx.latest_action_row(&mandate, brief["cycle"].as_str().unwrap());
    fx.write_checkpoint(&brief, &first, json!({
        "actions": [{"key": row.key, "kind": row.tool, "subject": acted, "result": "ok", "ref": null}],
        "conversation_ref": "conv-heartbeat", "notes": "Preserve this observation."
    }));
    fx.finish_cycle(&first);
    let skip = fx.cycle_run(&mandate, "heartbeat-skip");
    let result = fx.begin_cycle(&skip, now + Duration::hours(3));
    assert_eq!(result["cycle_count"], 0, "{result}");
    assert_eq!(result["skip_reason"], "unchanged", "{result}");
    let comments = task::get_task_comments(fx.runtime.stored(), &mandate).unwrap();
    let checkpoint = comments
        .iter()
        .filter_map(|comment| {
            match orbit_types::workflow::ResidentComment::parse(&comment.message).ok()? {
                orbit_types::workflow::ResidentComment::Checkpoint(checkpoint) => Some(checkpoint),
                _ => None,
            }
        })
        .next_back()
        .unwrap();
    assert_eq!(checkpoint.outcome, "unchanged");
    let shown = resident::show_resident_mandate(&fx.runtime, &mandate).unwrap();
    assert_eq!(shown["stalled"], false, "{shown}");
    fx.stop_run(&skip, JobRunState::Success);
    let request = orbit_core::adapter::tool_execution::run_tool(
        &fx.runtime,
        "orbit.decision.raise",
        json!({
            "task_id": acted, "model": "codex", "question": "Which next step?",
            "options": [
                {"label": "Proceed", "consequence": "Proceed now.", "recommended": true},
                {"label": "Wait", "consequence": "Wait for later."}
            ]
        }),
    )
    .unwrap();
    fx.update_task(
        &watched,
        TaskUpdateParams {
            status: Some(TaskStatus::Blocked),
            ..Default::default()
        },
    );
    let changed = fx.cycle_run(&mandate, "heartbeat-changed");
    let result = fx.begin_cycle(&changed, now + Duration::hours(6));
    assert_eq!(result["cycle_count"], 1, "{result}");
    assert_eq!(result["continuity"], "resumed", "{result}");
    assert_eq!(result["conversation_ref"], "conv-heartbeat");
    assert_eq!(result["checkpoints"][0]["cycle"], brief["cycle"]);
    assert_eq!(
        result["checkpoints"][0]["notes"],
        "Preserve this observation."
    );
    assert_eq!(result["checkpoints"][0]["actions"][0]["subject"], acted);
    assert!(
        result["open_requests"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["id"] == request["id"]),
        "{result}"
    );
    assert!(
        result["wake"]["reasons"]
            .as_array()
            .unwrap()
            .iter()
            .any(|reason| reason == "digest_changed")
    );

    let checkpoint = fx.write_checkpoint(
        &result,
        &changed,
        json!({
            "continuity": "resumed",
            "conversation_ref": "conv-heartbeat-next"
        }),
    );
    assert_eq!(
        checkpoint["checkpoint"]["continuity"], "resumed",
        "{checkpoint}"
    );
    let stored = task::get_task_comments(fx.runtime.stored(), &mandate)
        .unwrap()
        .iter()
        .filter_map(
            |comment| match ResidentComment::parse(&comment.message).ok()? {
                ResidentComment::Checkpoint(checkpoint)
                    if checkpoint.cycle == result["cycle"].as_str().unwrap() =>
                {
                    Some(checkpoint)
                }
                _ => None,
            },
        )
        .next_back()
        .unwrap();
    assert_eq!(stored.continuity, "resumed");
    assert_eq!(
        stored.conversation_ref.as_deref(),
        Some("conv-heartbeat-next")
    );
    fx.finish_cycle(&changed);
}

#[test]
fn a_sweep_due_alone_starts_a_model_when_nothing_changed() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::wake_scope::a_sweep_due_alone_starts_a_model_when_nothing_changed",
    ) {
        return;
    }
    let fx = fixture();
    let subject = fx.task("Keep the export green");
    let swept = unwatched_mandate(
        &fx,
        json!({"floor_minutes": 5, "heartbeat_minutes": 300, "sweep_minutes": 90}),
    );
    let shown = resident::show_resident_mandate(&fx.runtime, &swept).unwrap();
    assert_eq!(
        shown["mandate"]["cadence"],
        json!({"floor_minutes": 5, "heartbeat_minutes": 300, "sweep_minutes": 90}),
        "{shown}"
    );
    let now = Utc::now();
    acting_cycle(
        &fx,
        &swept,
        "resident-cycle-1",
        &subject,
        now + Duration::hours(8),
    );

    // Neither the heartbeat nor the sweep is due yet.
    let run = fx.cycle_run(&swept, "early");
    let result = fx.begin_cycle(&run, now + Duration::minutes(50));
    assert_eq!(result["skip_reason"], "not_due", "{result}");
    fx.stop_run(&run, JobRunState::Success);

    // The heartbeat is not due, so the sweep alone starts a model with
    // nothing changed.
    let run = fx.cycle_run(&swept, "sweep-1");
    let result = fx.begin_cycle(&run, now + Duration::minutes(95));
    assert_eq!(result["cycle_count"], 1, "{result}");
    let reasons = result["wake"]["reasons"].as_array().unwrap();
    assert!(reasons.contains(&json!("sweep")), "{result}");
    assert!(!reasons.contains(&json!("heartbeat")), "{result}");
}

/// The incident shape: heartbeat and sweep on the same cadence, so every
/// wake carries both reasons.
fn coincident_mandate(fx: &Fixture) -> (String, String, DateTime<Utc>) {
    coincident_mandate_with_rights(fx, &[])
}

/// [`coincident_mandate`] holding `rights`, so the attention its rights can act on qualifies.
fn coincident_mandate_with_rights(
    fx: &Fixture,
    rights: &[&str],
) -> (String, String, DateTime<Utc>) {
    let subject = fx.add_task(TaskAddParams {
        title: "Keep the export green".into(),
        description: "An acted-on subject".into(),
        acceptance_criteria: vec!["Green".into()],
        crew: Some("dk".into()),
        ..Default::default()
    });
    let mandate = unwatched_mandate(
        fx,
        json!({"floor_minutes": 5, "heartbeat_minutes": 60, "sweep_minutes": 60}),
    );
    if !rights.is_empty() {
        fx.grant(&mandate, rights);
    }
    let now = Utc::now();
    acting_cycle(
        fx,
        &mandate,
        "resident-cycle-1",
        &subject,
        now + Duration::hours(8),
    );
    (subject, mandate, now)
}

#[test]
fn a_sweep_coinciding_with_the_heartbeat_skips_when_nothing_changed() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::wake_scope::a_sweep_coinciding_with_the_heartbeat_skips_when_nothing_changed",
    ) {
        return;
    }
    let fx = fixture();
    let (_, mandate, now) = coincident_mandate(&fx);
    // Every hourly wake carries heartbeat and sweep; none starts a model, and
    // the unchanged checkpoint leaves the sweep clock where the last launch put it.
    for hour in 1..=3 {
        let run = fx.cycle_run(&mandate, &format!("hourly-{hour}"));
        let result = fx.begin_cycle(&run, now + Duration::minutes(61 * hour));
        assert_eq!(result["cycle_count"], 0, "{result}");
        assert_eq!(result["skip_reason"], "unchanged", "{result}");
        fx.stop_run(&run, JobRunState::Success);
    }
    let launches = task::get_task_history(fx.runtime.stored(), &mandate)
        .unwrap()
        .iter()
        .filter(|entry| entry.event == "resident_model_launched")
        .count();
    assert_eq!(launches, 1, "only the acting cycle launched a model");
}

#[test]
fn a_coinciding_sweep_that_finds_a_change_still_starts_a_model() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::wake_scope::a_coinciding_sweep_that_finds_a_change_still_starts_a_model",
    ) {
        return;
    }
    let fx = fixture();
    let (subject, mandate, now) = coincident_mandate(&fx);
    let run = fx.cycle_run(&mandate, "hourly-1");
    let result = fx.begin_cycle(&run, now + Duration::minutes(61));
    assert_eq!(result["skip_reason"], "unchanged", "{result}");
    fx.stop_run(&run, JobRunState::Success);

    fx.update_task(
        &subject,
        TaskUpdateParams {
            status: Some(TaskStatus::Blocked),
            ..Default::default()
        },
    );
    let run = fx.cycle_run(&mandate, "hourly-2");
    let result = fx.begin_cycle(&run, now + Duration::minutes(122));
    assert_eq!(result["cycle_count"], 1, "{result}");
    let reasons = result["wake"]["reasons"].as_array().unwrap();
    for reason in ["digest_changed", "heartbeat", "sweep"] {
        assert!(reasons.contains(&json!(reason)), "{result}");
    }
}

#[test]
fn a_coinciding_sweep_that_finds_new_attention_starts_a_model_once() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::wake_scope::a_coinciding_sweep_that_finds_new_attention_starts_a_model_once",
    ) {
        return;
    }
    let fx = fixture();
    let (_, mandate, now) = coincident_mandate_with_rights(&fx, &["dispatch"]);
    let run = fx.cycle_run(&mandate, "hourly-1");
    let result = fx.begin_cycle(&run, now + Duration::minutes(61));
    assert_eq!(result["skip_reason"], "unchanged", "{result}");
    fx.stop_run(&run, JobRunState::Success);

    // A task nothing watches or acted on blocks: once it has stood for the
    // condition hold, it joins the wake baseline (`digest_changed`) alongside
    // the coinciding heartbeat and sweep.
    let blocked = fx.task("Blocked delivery task");
    super::would_wake::block_with_final_recovery(
        &fx.runtime,
        &fx.repo,
        &blocked,
        Some(&super::would_wake::escalate_without_options()),
    );
    let at = now + Duration::minutes(122);
    let run = fx.cycle_run(&mandate, "hourly-2");
    let brief = fx.begin_cycle(&run, at);
    assert_eq!(brief["cycle_count"], 1, "{brief}");
    let reasons = brief["wake"]["reasons"].as_array().unwrap();
    for reason in ["digest_changed", "heartbeat", "sweep"] {
        assert!(reasons.contains(&json!(reason)), "{brief}");
    }
    fx.append_history_at(
        &mandate,
        "resident_model_launched",
        brief["cycle"].as_str().unwrap().into(),
        at,
    );
    fx.checkpoint(&brief, &run);
    fx.finish_cycle(&run);

    // The read is recorded, so the same attention no longer forces a model.
    let run = fx.cycle_run(&mandate, "hourly-3");
    let result = fx.begin_cycle(&run, now + Duration::minutes(183));
    assert_eq!(result["cycle_count"], 0, "{result}");
    assert_eq!(result["skip_reason"], "unchanged", "{result}");
    fx.stop_run(&run, JobRunState::Success);

    // A further item is new again.
    let second = fx.task("Second blocked task");
    super::would_wake::block_with_final_recovery(
        &fx.runtime,
        &fx.repo,
        &second,
        Some(&super::would_wake::escalate_without_options()),
    );
    let run = fx.cycle_run(&mandate, "hourly-4");
    let result = fx.begin_cycle(&run, now + Duration::minutes(244));
    assert_eq!(result["cycle_count"], 1, "{result}");
}

#[test]
fn a_coinciding_sweep_skips_when_unchanged_attention_is_already_present() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::wake_scope::a_coinciding_sweep_skips_when_unchanged_attention_is_already_present",
    ) {
        return;
    }
    let fx = fixture();
    let (_, mandate, now) = coincident_mandate_with_rights(&fx, &["dispatch"]);
    let blocked = fx.task("Blocked delivery task");
    super::would_wake::block_with_final_recovery(
        &fx.runtime,
        &fx.repo,
        &blocked,
        Some(&super::would_wake::escalate_without_options()),
    );
    // The first read of standing attention starts one model; a later one with
    // the same item and the same wake baseline skips.
    let at = now + Duration::minutes(61);
    let run = fx.cycle_run(&mandate, "hourly-1");
    let brief = fx.begin_cycle(&run, at);
    assert_eq!(brief["cycle_count"], 1, "{brief}");
    fx.append_history_at(
        &mandate,
        "resident_model_launched",
        brief["cycle"].as_str().unwrap().into(),
        at,
    );
    fx.checkpoint(&brief, &run);
    fx.finish_cycle(&run);
    for hour in 2..=3 {
        let run = fx.cycle_run(&mandate, &format!("hourly-{hour}"));
        let result = fx.begin_cycle(&run, at + Duration::minutes(61 * (hour - 1)));
        assert_eq!(result["skip_reason"], "unchanged", "{result}");
        fx.stop_run(&run, JobRunState::Success);
    }
}

#[test]
fn the_unchanged_skip_guards_still_hold_for_a_coinciding_sweep() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::wake_scope::the_unchanged_skip_guards_still_hold_for_a_coinciding_sweep",
    ) {
        return;
    }
    let fx = fixture();
    let (subject, mandate, now) = coincident_mandate(&fx);

    // An open request on a task the resident acted on keeps the cycle.
    orbit_core::adapter::tool_execution::run_tool(
        &fx.runtime,
        "orbit.decision.raise",
        json!({
            "task_id": subject, "model": "codex", "question": "Which next step?",
            "options": [
                {"label": "Proceed", "consequence": "Proceed now.", "recommended": true},
                {"label": "Wait", "consequence": "Wait for later."}
            ]
        }),
    )
    .unwrap();
    let run = fx.cycle_run(&mandate, "hourly-open-request");
    let result = fx.begin_cycle(&run, now + Duration::minutes(61));
    assert_eq!(result["cycle_count"], 1, "{result}");
    let reasons = result["wake"]["reasons"].as_array().unwrap();
    assert!(reasons.contains(&json!("sweep")), "{result}");
    assert!(!reasons.contains(&json!("digest_changed")), "{result}");
}

#[test]
fn a_sweep_alongside_a_manager_wake_still_starts_a_model() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::wake_scope::a_sweep_alongside_a_manager_wake_still_starts_a_model",
    ) {
        return;
    }
    let fx = fixture();
    let (_, mandate, now) = coincident_mandate(&fx);
    call(
        &fx.runtime,
        "orbit.resident.control",
        json!({"task_id": mandate, "action": "wake", "reason": "Look now"}),
        McpCapability::Operator,
    )
    .unwrap();
    let run = fx.cycle_run(&mandate, "hourly-wake");
    let result = fx.begin_cycle(&run, now + Duration::minutes(61));
    assert_eq!(result["cycle_count"], 1, "{result}");
    assert!(
        result["wake"]["reasons"]
            .as_array()
            .unwrap()
            .contains(&json!("wake")),
        "{result}"
    );
}

#[test]
fn a_mandate_without_a_sweep_never_starts_a_model_on_an_unchanged_heartbeat() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::wake_scope::a_mandate_without_a_sweep_never_starts_a_model_on_an_unchanged_heartbeat",
    ) {
        return;
    }
    let fx = fixture();
    let subject = fx.task("Keep the export green");
    let plain = unwatched_mandate(&fx, json!({"floor_minutes": 5, "heartbeat_minutes": 20}));
    let now = Utc::now();
    acting_cycle(
        &fx,
        &plain,
        "resident-cycle-1",
        &subject,
        now + Duration::hours(8),
    );
    let run = fx.cycle_run(&plain, "heartbeat-late");
    let result = fx.begin_cycle(&run, now + Duration::hours(30));
    assert_eq!(result["cycle_count"], 0, "{result}");
    assert_eq!(result["skip_reason"], "unchanged", "{result}");
    fx.stop_run(&run, JobRunState::Success);

    // A sweep below the floor is refused: the mandate is invalid.
    let low = unwatched_mandate(
        &fx,
        json!({"floor_minutes": 10, "heartbeat_minutes": 20, "sweep_minutes": 5}),
    );
    let shown = resident::show_resident_mandate(&fx.runtime, &low).unwrap();
    assert_eq!(shown["state"], "invalid", "{shown}");
}

#[test]
fn abandoned_sweep_stays_due_until_provider_launch() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::wake_scope::abandoned_sweep_stays_due_until_provider_launch",
    ) {
        return;
    }
    let fx = fixture();
    let subject = fx.task("Keep the export green");
    let mandate = unwatched_mandate(
        &fx,
        json!({"floor_minutes": 5, "heartbeat_minutes": 300, "sweep_minutes": 90}),
    );
    let now = Utc::now();
    acting_cycle(
        &fx,
        &mandate,
        "initial-launch",
        &subject,
        now + Duration::hours(8),
    );
    let abandoned = fx.cycle_run(&mandate, "abandoned-sweep");
    let brief = fx.begin_cycle(&abandoned, now + Duration::minutes(95));
    assert!(
        brief["wake"]["reasons"]
            .as_array()
            .unwrap()
            .contains(&json!("sweep")),
        "{brief}"
    );
    fx.stop_run(&abandoned, JobRunState::Failed);
    let retry = fx.cycle_run(&mandate, "sweep-recovery");
    let recovered = fx.begin_cycle(&retry, now + Duration::minutes(101));
    let reasons = recovered["wake"]["reasons"].as_array().unwrap();
    assert!(reasons.contains(&json!("sweep")), "{recovered}");
    assert!(
        reasons
            .iter()
            .any(|r| r.as_str().is_some_and(|r| r.starts_with("recovery:"))),
        "{recovered}"
    );
    fx.append_history_at(
        &mandate,
        "resident_model_launched",
        recovered["cycle"].as_str().unwrap().into(),
        now + Duration::minutes(101),
    );
    fx.write_checkpoint(
        &recovered,
        &retry,
        json!({"next_wake": {"reason": "planned", "not_before": now + Duration::hours(8)}}),
    );
    fx.finish_cycle(&retry);
    let later = fx.cycle_run(&mandate, "after-launch");
    let skipped = fx.begin_cycle(&later, now + Duration::minutes(126));
    assert_eq!(skipped["skip_reason"], "not_due", "{skipped}");
    fx.stop_run(&later, JobRunState::Success);
    let next = fx.cycle_run(&mandate, "next-sweep");
    let result = fx.begin_cycle(&next, now + Duration::minutes(192));
    assert!(
        result["wake"]["reasons"]
            .as_array()
            .unwrap()
            .contains(&json!("sweep")),
        "{result}"
    );
}

#[test]
fn a_coinciding_sweep_does_not_skip_when_attention_is_degraded_and_skips_once_complete() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::wake_scope::a_coinciding_sweep_does_not_skip_when_attention_is_degraded_and_skips_once_complete",
    ) {
        return;
    }
    use orbit_core::runtime::workspace::catalog::FederatedWorkspaceTarget;
    use std::sync::Arc;

    let mut fx = fixture();
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let other_global = root.path().join("other-global");
    let other_repo = root.path().join("other-repo");
    std::fs::create_dir_all(&other_global).unwrap();
    std::fs::create_dir_all(other_repo.join(".orbit")).unwrap();
    std::fs::write(other_repo.join(".orbit/config.toml"), CONFIG).unwrap();
    let other_raw =
        orbit_core::composition::from_roots(&other_global, &other_repo.join(".orbit")).unwrap();
    let home_id = fx.runtime.base().workspace_id().unwrap();
    let other_id = other_raw.base().workspace_id().unwrap();
    assert_ne!(home_id, other_id);
    let targets = vec![
        FederatedWorkspaceTarget {
            workspace_id: home_id.clone(),
            name: fx.runtime.base().workspace_label(),
            repo_root: fx.repo.clone(),
        },
        FederatedWorkspaceTarget {
            workspace_id: other_id.clone(),
            name: "other".into(),
            repo_root: other_repo,
        },
    ];
    let catalog = Arc::new(super::would_wake::TwoWorkspaces {
        targets,
        runtimes: vec![fx.runtime.clone(), other_raw.clone()],
    });
    fx.runtime = orbit_core::runtime::with_workspace_catalog(fx.runtime.clone(), catalog.clone());
    let other_runtime = orbit_core::runtime::with_workspace_catalog(other_raw, catalog);
    let other_task = task::add_task(
        &other_runtime,
        TaskAddParams {
            title: "Task in covered workspace".into(),
            description: "Keeps a task id handy for recovery.".into(),
            acceptance_criteria: vec!["Read cleanly.".into()],
            ..Default::default()
        },
    )
    .unwrap()
    .id;

    let subject = fx.task("Keep the export green");
    let mandate = fx.add_task(TaskAddParams {
        title: "[orchestration]: multi-ws sweep - sol".into(),
        tags: vec!["resident".into()],
        ..Default::default()
    });
    let body = json!({
        "schema": "resident.mandate/v1",
        "goal": "Keep both workspaces moving",
        "exit_criteria": ["The operator ends the mandate"],
        "workspaces": [home_id, other_id],
        "crew": "sol",
        "cadence": {"floor_minutes": 5, "heartbeat_minutes": 60, "sweep_minutes": 60}
    });
    fx.update_task(
        &mandate,
        TaskUpdateParams {
            upsert_artifacts: vec![TaskArtifact::from_text(
                "resident/mandate.json",
                body.to_string(),
            )],
            ..Default::default()
        },
    );
    fx.operator_call(
        "orbit.resident.grant",
        json!({
            "task_id": mandate,
            "add": ["dispatch"],
            "workspaces": [home_id, other_id],
        }),
    );
    let now = Utc::now();
    acting_cycle(
        &fx,
        &mandate,
        "resident-cycle-1",
        &subject,
        now + Duration::hours(8),
    );

    // First coincident sweep: complete read with no qualifying attention skips.
    let run = fx.cycle_run(&mandate, "hourly-1");
    let result = fx.begin_cycle(&run, now + Duration::minutes(61));
    assert_eq!(result["cycle_count"], 0, "{result}");
    assert_eq!(result["skip_reason"], "unchanged", "{result}");
    fx.stop_run(&run, JobRunState::Success);

    // A pending task commit in the other covered workspace degrades attention
    // while leaving visible items empty (same visible digest as hourly-1).
    let connection = rusqlite::Connection::open(other_global.join("orbit.db")).unwrap();
    connection
        .execute(
            "INSERT INTO task_commit_journal \
                 (journal_id, workspace_id, task_id, state, intent_json, created_at) \
             VALUES (?1, ?2, ?3, 'prepared', '{}', ?4)",
            rusqlite::params![
                "sweep-degraded-pending",
                other_id,
                other_task,
                Utc::now().to_rfc3339()
            ],
        )
        .unwrap();

    // Repeated degraded reads must not record an `unchanged` skip.
    for (hour, key) in [(2, "hourly-2"), (3, "hourly-3")] {
        let at = now + Duration::minutes(61 * hour);
        let run = fx.cycle_run(&mandate, key);
        let brief = fx.begin_cycle(&run, at);
        assert_eq!(brief["cycle_count"], 1, "{brief}");
        let reasons = brief["wake"]["reasons"].as_array().unwrap();
        assert!(reasons.contains(&json!("heartbeat")), "{brief}");
        assert!(reasons.contains(&json!("sweep")), "{brief}");
        assert!(!reasons.contains(&json!("digest_changed")), "{brief}");
        fx.append_history_at(
            &mandate,
            "resident_model_launched",
            brief["cycle"].as_str().unwrap().into(),
            at,
        );
        fx.checkpoint(&brief, &run);
        fx.finish_cycle(&run);
    }

    // Once the pending commit is cleared, the complete read matches the
    // earlier complete baseline and records `unchanged`.
    task::get_task_history(other_runtime.stored(), &other_task).unwrap();
    let run = fx.cycle_run(&mandate, "hourly-4");
    let result = fx.begin_cycle(&run, now + Duration::minutes(244));
    assert_eq!(result["cycle_count"], 0, "{result}");
    assert_eq!(result["skip_reason"], "unchanged", "{result}");
    fx.stop_run(&run, JobRunState::Success);
}

#[test]
fn a_coinciding_sweep_does_not_skip_when_attention_is_capped() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::wake_scope::a_coinciding_sweep_does_not_skip_when_attention_is_capped",
    ) {
        return;
    }
    let fx = fixture();
    let (_, mandate, now) = coincident_mandate_with_rights(&fx, &["dispatch"]);

    // Seed 200 qualifying blocked tasks (the per-workspace candidate cap).
    for i in 0..200 {
        let task_id = fx.task(&format!("Blocked task {i:03}"));
        super::would_wake::block_with_final_recovery(
            &fx.runtime,
            &fx.repo,
            &task_id,
            Some(&super::would_wake::escalate_without_options()),
        );
    }

    // Complete 200-item read starts a model once, then skips when unchanged.
    let at = now + Duration::minutes(61);
    let run = fx.cycle_run(&mandate, "hourly-1");
    let brief = fx.begin_cycle(&run, at);
    assert_eq!(brief["cycle_count"], 1, "{brief}");
    fx.append_history_at(
        &mandate,
        "resident_model_launched",
        brief["cycle"].as_str().unwrap().into(),
        at,
    );
    fx.checkpoint(&brief, &run);
    fx.finish_cycle(&run);

    let run = fx.cycle_run(&mandate, "hourly-2");
    let skipped = fx.begin_cycle(&run, now + Duration::minutes(122));
    assert_eq!(skipped["cycle_count"], 0, "{skipped}");
    assert_eq!(skipped["skip_reason"], "unchanged", "{skipped}");
    fx.stop_run(&run, JobRunState::Success);

    // A 201st blocked task sorts after the 200 older items, leaving the
    // visible 200-item slice identical while `counts.truncated` is true.
    let overflow = fx.task("Blocked task 200 (overflow)");
    super::would_wake::block_with_final_recovery(
        &fx.runtime,
        &fx.repo,
        &overflow,
        Some(&super::would_wake::escalate_without_options()),
    );

    // Repeated capped sweeps must not record `unchanged`.
    for (hour, key) in [(3, "hourly-3"), (4, "hourly-4")] {
        let cycle_at = now + Duration::minutes(61 * hour);
        let run = fx.cycle_run(&mandate, key);
        let brief = fx.begin_cycle(&run, cycle_at);
        assert_eq!(brief["cycle_count"], 1, "{brief}");
        let reasons = brief["wake"]["reasons"].as_array().unwrap();
        assert!(reasons.contains(&json!("heartbeat")), "{brief}");
        assert!(reasons.contains(&json!("sweep")), "{brief}");
        assert!(!reasons.contains(&json!("digest_changed")), "{brief}");
        fx.append_history_at(
            &mandate,
            "resident_model_launched",
            brief["cycle"].as_str().unwrap().into(),
            cycle_at,
        );
        fx.checkpoint(&brief, &run);
        fx.finish_cycle(&run);
    }

    // Resolving the 201st task restores a complete 200-item read matching the
    // last complete baseline, so the next coincident sweep skips `unchanged`.
    fx.update_task(
        &overflow,
        TaskUpdateParams {
            status: Some(TaskStatus::Backlog),
            ..Default::default()
        },
    );
    let run = fx.cycle_run(&mandate, "hourly-5");
    let result = fx.begin_cycle(&run, now + Duration::minutes(305));
    assert_eq!(result["cycle_count"], 0, "{result}");
    assert_eq!(result["skip_reason"], "unchanged", "{result}");
    fx.stop_run(&run, JobRunState::Success);
}

/// Move `id`'s last write past every recorded one, as a write that left no
/// record of who made it does.
fn leave_last_write_unrecorded(fx: &Fixture, id: &str) {
    use orbit_store::maintenance::task_registry::{TaskRegistryStore, task_registry_path};
    use orbit_types::task::{TASK_ENVELOPE_FILE_NAME, TaskEnvelopeV2};

    let base = fx.runtime.base();
    let registry = TaskRegistryStore::open(&task_registry_path(&base.global_root())).unwrap();
    let path = registry
        .canonical_task_bundle_path(&base.workspace_id().unwrap(), id)
        .unwrap()
        .join(TASK_ENVELOPE_FILE_NAME);
    let mut envelope: TaskEnvelopeV2 =
        serde_yaml::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    envelope.updated_at += Duration::seconds(1);
    std::fs::write(&path, serde_yaml::to_string(&envelope).unwrap()).unwrap();
}

/// A blocked task whose last write names nobody may or may not still wait on
/// someone. Attention says it could not tell, so a sweep starts a model
/// instead of recording the read it is missing from as `unchanged`.
#[test]
fn a_coinciding_sweep_does_not_skip_when_a_block_cannot_be_judged() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::wake_scope::a_coinciding_sweep_does_not_skip_when_a_block_cannot_be_judged",
    ) {
        return;
    }
    let fx = fixture();
    let (_, mandate, now) = coincident_mandate_with_rights(&fx, &["dispatch"]);
    let run = fx.cycle_run(&mandate, "hourly-1");
    let skipped = fx.begin_cycle(&run, now + Duration::minutes(61));
    assert_eq!(skipped["skip_reason"], "unchanged", "{skipped}");
    fx.stop_run(&run, JobRunState::Success);

    let blocked = fx.task("Blocked by a write nobody recorded");
    super::would_wake::block_with_final_recovery(
        &fx.runtime,
        &fx.repo,
        &blocked,
        Some(&super::would_wake::escalate_without_options()),
    );
    leave_last_write_unrecorded(&fx, &blocked);

    let run = fx.cycle_run(&mandate, "hourly-2");
    let brief = fx.begin_cycle(&run, now + Duration::minutes(122));
    assert_eq!(brief["cycle_count"], 1, "{brief}");
    let reasons = brief["wake"]["reasons"].as_array().unwrap();
    assert!(reasons.contains(&json!("sweep")), "{brief}");
    assert!(!reasons.contains(&json!("digest_changed")), "{brief}");

    let attention = fx.operator_call("orbit.attention", json!({"kind": ["blocked"]}));
    assert_eq!(attention["items"], json!([]), "{attention}");
    let gaps = attention["degraded"].as_array().unwrap();
    assert_eq!(gaps.len(), 1, "{attention}");
    assert_eq!(gaps[0]["kind"], "blocked", "{attention}");
    assert_eq!(gaps[0]["code"], "source_unavailable", "{attention}");
    assert!(
        gaps[0]["message"].as_str().unwrap().contains(&blocked),
        "{attention}"
    );
}

/// A held condition the last checkpoint recorded stays in the baseline across a
/// degraded read, so the next complete read neither wakes the mandate nor
/// re-delivers it.
#[test]
fn a_degraded_read_keeps_held_conditions_in_the_baseline() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::wake_scope::a_degraded_read_keeps_held_conditions_in_the_baseline",
    ) {
        return;
    }
    use orbit_core::runtime::workspace::catalog::FederatedWorkspaceTarget;
    use std::sync::Arc;

    let mut fx = fixture();
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let other_global = root.path().join("other-global");
    let other_repo = root.path().join("other-repo");
    std::fs::create_dir_all(&other_global).unwrap();
    std::fs::create_dir_all(other_repo.join(".orbit")).unwrap();
    std::fs::write(other_repo.join(".orbit/config.toml"), CONFIG).unwrap();
    let other_raw =
        orbit_core::composition::from_roots(&other_global, &other_repo.join(".orbit")).unwrap();
    let home_id = fx.runtime.base().workspace_id().unwrap();
    let other_id = other_raw.base().workspace_id().unwrap();
    let catalog = Arc::new(super::would_wake::TwoWorkspaces {
        targets: vec![
            FederatedWorkspaceTarget {
                workspace_id: home_id.clone(),
                name: fx.runtime.base().workspace_label(),
                repo_root: fx.repo.clone(),
            },
            FederatedWorkspaceTarget {
                workspace_id: other_id.clone(),
                name: "other".into(),
                repo_root: other_repo.clone(),
            },
        ],
        runtimes: vec![fx.runtime.clone(), other_raw.clone()],
    });
    fx.runtime = orbit_core::runtime::with_workspace_catalog(fx.runtime.clone(), catalog.clone());
    let other_runtime = orbit_core::runtime::with_workspace_catalog(other_raw, catalog);
    let add_other = |title: &str| {
        task::add_task(
            &other_runtime,
            TaskAddParams {
                title: title.into(),
                description: "A task in the other covered workspace.".into(),
                acceptance_criteria: vec!["Done".into()],
                ..Default::default()
            },
        )
        .unwrap()
        .id
    };
    let held = add_other("Held blocked task");
    let journaled = add_other("Task with a pending commit");

    let mandate = fx.add_task(TaskAddParams {
        title: "[orchestration]: multi-ws condition baseline - sol".into(),
        tags: vec!["resident".into()],
        ..Default::default()
    });
    fx.update_task(
        &mandate,
        TaskUpdateParams {
            upsert_artifacts: vec![TaskArtifact::from_text(
                "resident/mandate.json",
                json!({
                    "schema": "resident.mandate/v1",
                    "goal": "Keep both workspaces moving",
                    "exit_criteria": ["The operator ends the mandate"],
                    "workspaces": [home_id, other_id],
                    "crew": "sol",
                    "cadence": {"floor_minutes": 5, "heartbeat_minutes": 60}
                })
                .to_string(),
            )],
            ..Default::default()
        },
    );
    fx.operator_call(
        "orbit.resident.grant",
        json!({"task_id": mandate, "add": ["dispatch"], "workspaces": [home_id, other_id]}),
    );
    super::would_wake::block_with_final_recovery(
        &other_runtime,
        &other_repo,
        &held,
        Some(&super::would_wake::escalate_without_options()),
    );

    // The first cycle sees the held condition and records it in its baseline.
    let now = Utc::now() + Duration::minutes(11);
    let run = fx.cycle_run(&mandate, "cond-baseline-1");
    let brief = fx.begin_cycle(&run, now);
    assert_eq!(brief["cycle_count"], 1, "{brief}");
    assert_eq!(brief["condition_items_total"], 1, "{brief}");
    fx.append_history_at(
        &mandate,
        "resident_model_launched",
        brief["cycle"].as_str().unwrap().into(),
        now,
    );
    fx.checkpoint(&brief, &run);
    fx.finish_cycle(&run);

    // A pending task commit degrades the other workspace's read.
    let connection = rusqlite::Connection::open(other_global.join("orbit.db")).unwrap();
    connection
        .execute(
            "INSERT INTO task_commit_journal \
                 (journal_id, workspace_id, task_id, state, intent_json, created_at) \
             VALUES (?1, ?2, ?3, 'prepared', '{}', ?4)",
            rusqlite::params![
                "condition-baseline-pending",
                other_id,
                journaled,
                Utc::now().to_rfc3339()
            ],
        )
        .unwrap();
    let run = fx.cycle_run(&mandate, "cond-baseline-2");
    let skipped = fx.begin_cycle(&run, now + Duration::minutes(61));
    assert_eq!(skipped["cycle_count"], 0, "{skipped}");
    assert_eq!(skipped["skip_reason"], "unchanged", "{skipped}");
    fx.stop_run(&run, JobRunState::Success);

    // The degraded read is gone: the condition the resident already saw
    // starts no cycle and is not delivered again.
    connection
        .execute("DELETE FROM task_commit_journal", [])
        .unwrap();
    let run = fx.cycle_run(&mandate, "cond-baseline-3");
    let complete = fx.begin_cycle(&run, now + Duration::minutes(122));
    assert_eq!(complete["cycle_count"], 0, "{complete}");
    assert_eq!(complete["skip_reason"], "unchanged", "{complete}");
    fx.stop_run(&run, JobRunState::Success);
}

#[test]
fn outside_agent_comment_after_early_clear_wakes_while_cycle_writes_stay_suppressed() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::wake_scope::outside_agent_comment_after_early_clear_wakes_while_cycle_writes_stay_suppressed",
    ) {
        return;
    }
    use chrono::TimeZone;
    use orbit_store::contract::TaskHistoryUpdateParams;
    use orbit_types::task::TaskComment;
    use orbit_types::workflow::{
        RESIDENT_CYCLE_CHANGED_EVENT, RESIDENT_CYCLE_GRANTED_EVENT, ResidentCheckpoint,
        ResidentCheckpointAuthority, ResidentCheckpointWake, ResidentCycleChange,
        ResidentCycleGrant, ResidentLiveCycle, ResidentNextWake,
    };

    let fx = fixture();
    let mandate = unwatched_mandate(&fx, json!({"floor_minutes": 10, "heartbeat_minutes": 120}));
    let t0 = Utc.with_ymd_and_hms(2030, 1, 1, 12, 0, 0).unwrap();

    // Run one initial cycle to obtain the exact baseline wake items/digest
    // for this unwatched mandate before seeding a fixed-timestamp cycle.
    let initial = fx.cycle_run(&mandate, "initial-baseline");
    let initial_brief = fx.begin_cycle(&initial, t0 - Duration::hours(4));
    assert_eq!(initial_brief["cycle_count"], 1, "{initial_brief}");
    let baseline_digest = initial_brief["wake"]["digest"]
        .as_str()
        .unwrap()
        .to_string();
    let baseline_items: std::collections::BTreeMap<String, String> =
        serde_json::from_value(initial_brief["authority"]["wake_items"].clone()).unwrap();
    fx.checkpoint(&initial_brief, &initial);
    fx.finish_cycle(&initial);

    let append_comment_at = |by: &str, message: String, at: DateTime<Utc>| {
        fx.runtime
            .stored()
            .stores()
            .task_history()
            .update_task_history(
                &mandate,
                TaskHistoryUpdateParams {
                    actor: by.into(),
                    append_comments: vec![TaskComment {
                        actor: None,
                        at,
                        by: by.into(),
                        message,
                        operation_id: None,
                    }],
                    ..Default::default()
                },
            )
            .unwrap();
    };

    // Seed a fixed-timestamp cycle starting at t0 with a 45-minute lease.
    let fixed_run = fx.cycle_run(&mandate, "fixed-cycle");
    let fixed_cycle = format!("rcy-{fixed_run}");
    let live = ResidentLiveCycle {
        cycle: fixed_cycle.clone(),
        run_id: fixed_run.clone(),
        expires_at: t0 + Duration::minutes(45),
    };
    fx.append_history_at(
        &mandate,
        RESIDENT_CYCLE_CHANGED_EVENT,
        ResidentCycleChange::Started(live).to_note().unwrap(),
        t0,
    );
    let grant = ResidentCycleGrant {
        cycle: fixed_cycle.clone(),
        run_id: fixed_run.clone(),
        rights: Vec::new(),
        workspaces: Vec::new(),
        observe_only: false,
        narrowed_by: None,
        recovery_of: None,
        digest: baseline_digest.clone(),
        reasons: vec!["heartbeat".into()],
        wake_items: Some(baseline_items),
    };
    fx.append_history_at(
        &mandate,
        RESIDENT_CYCLE_GRANTED_EVENT,
        serde_json::to_string(&grant).unwrap(),
        t0,
    );

    // Cycle's own plain agent comment during its live window (t0 + 1m) and checkpoint (t0 + 1m30s).
    append_comment_at(
        "codex",
        "Cycle's own working note.".into(),
        t0 + Duration::minutes(1),
    );
    let checkpoint = ResidentCheckpoint {
        schema: 1,
        mandate: mandate.clone(),
        cycle: fixed_cycle.clone(),
        run_id: fixed_run.clone(),
        crew: "sol".into(),
        recovery_of: None,
        wake: ResidentCheckpointWake {
            reasons: vec!["heartbeat".into()],
            digest: baseline_digest,
        },
        authority: ResidentCheckpointAuthority {
            rights: Vec::new(),
            observe_only: false,
            narrowed_by: None,
        },
        actions: Vec::new(),
        decisions: Vec::new(),
        consensus_decisions: Vec::new(),
        requests: Vec::new(),
        costs: Vec::new(),
        notes: "Completed fixed cycle.".into(),
        next_wake: ResidentNextWake {
            reason: "heartbeat".into(),
            not_before: t0 + Duration::minutes(120),
        },
        continuity: "off".into(),
        continuity_reason: None,
        outcome: "idle".into(),
        probe: false,
        error: None,
        conversation_ref: None,
    };
    append_comment_at(
        "codex",
        serde_json::to_string(&ResidentComment::Checkpoint(Box::new(checkpoint))).unwrap(),
        t0 + Duration::seconds(90),
    );

    // 1. Before early clear (t0 + 1m45s): cycle is still live; automation and begin both withhold.
    let while_live = t0 + Duration::seconds(105);
    assert!(!fx.due_mandates(while_live).contains(&mandate));
    let live_probe = fx.cycle_run(&mandate, "probe-while-live");
    let skipped = fx.begin_cycle(&live_probe, while_live);
    assert_eq!(skipped["cycle_count"], 0, "{skipped}");
    assert_eq!(skipped["skip_reason"], "cycle_live", "{skipped}");
    fx.stop_run(&live_probe, JobRunState::Success);

    // 2. Early clear at t0 + 2m (43 minutes before original lease expiry t0 + 45m).
    fx.append_history_at(
        &mandate,
        RESIDENT_CYCLE_CHANGED_EVENT,
        ResidentCycleChange::Cleared.to_note().unwrap(),
        t0 + Duration::minutes(2),
    );
    fx.stop_run(&fixed_run, JobRunState::Success);

    // After early clear and past the 10-minute floor (t0 + 11m < t0 + 45m),
    // the cycle's own comment from t0 + 1m remains suppressed in both
    // automation observation and begin.
    let after_floor = t0 + Duration::minutes(11);
    assert!(
        !fx.due_mandates(after_floor).contains(&mandate),
        "cycle's own write must stay suppressed after early clear"
    );
    let own_write_probe = fx.cycle_run(&mandate, "probe-own-write-suppressed");
    let skipped = fx.begin_cycle(&own_write_probe, after_floor);
    assert_eq!(skipped["cycle_count"], 0, "{skipped}");
    assert_eq!(skipped["skip_reason"], "not_due", "{skipped}");
    fx.stop_run(&own_write_probe, JobRunState::Success);

    // 3. Another agent writes a plain comment at t0 + 3m (after early clear at
    //    t0 + 2m, still well before original lease expiry t0 + 45m).
    append_comment_at(
        "claude",
        "External agent flagged a new blocker.".into(),
        t0 + Duration::minutes(3),
    );

    // Before the floor (t0 + 5m): automation and begin both withhold for `cadence_floor`.
    let before_floor = t0 + Duration::minutes(5);
    assert!(!fx.due_mandates(before_floor).contains(&mandate));
    let floor_probe = fx.cycle_run(&mandate, "probe-before-floor");
    let skipped = fx.begin_cycle(&floor_probe, before_floor);
    assert_eq!(skipped["cycle_count"], 0, "{skipped}");
    assert_eq!(skipped["skip_reason"], "cadence_floor", "{skipped}");
    fx.stop_run(&floor_probe, JobRunState::Success);

    // After the floor (t0 + 11m, still before original expiry t0 + 45m):
    // automation observation sees the mandate due and begin starts the cycle
    // with `digest_changed` carrying the external agent's comment.
    assert!(
        fx.due_mandates(after_floor).contains(&mandate),
        "outside agent comment after early clear must wake automation after floor"
    );
    let wake_run = fx.cycle_run(&mandate, "wake-after-early-clear");
    let brief = fx.begin_cycle(&wake_run, after_floor);
    assert_eq!(brief["cycle_count"], 1, "{brief}");
    assert_eq!(
        brief["wake"]["reasons"],
        json!(["digest_changed"]),
        "{brief}"
    );
    assert!(
        brief["comments_since_last_cycle"]
            .as_array()
            .unwrap()
            .iter()
            .any(|msg| msg["by"] == "claude"
                && msg["message"] == "External agent flagged a new blocker."),
        "brief comments should carry the outside agent's comment: {brief}"
    );
    fx.checkpoint(&brief, &wake_run);
    fx.finish_cycle(&wake_run);
}

/// Complete a live cycle where `write_comment` runs while `run` is active,
/// assert the stored comment's `by` label, and verify that the mandate wakes
/// once after the floor and stays quiet after that wake cycle finishes.
fn assert_live_cycle_person_comment_wakes_once(
    fx: &Fixture,
    key_prefix: &str,
    expected_by: &str,
    message: &str,
    write_comment: impl FnOnce(&str, &str),
) {
    let (_, mandate) = fx.watched_mandate(&format!("Live comment wake {key_prefix}"));
    let t0 = Utc::now();
    let (run, brief) = fx.start_cycle(&mandate, &format!("{key_prefix}-cycle-1"), t0);
    write_comment(&mandate, &run);
    let stored = task::get_task_comments(fx.runtime.stored(), &mandate)
        .unwrap()
        .into_iter()
        .find(|comment| comment.message == message)
        .expect("comment should be persisted on the mandate");
    assert_eq!(stored.by, expected_by, "stored comment author");
    fx.checkpoint(&brief, &run);
    fx.finish_cycle(&run);

    let wake_at = t0 + Duration::minutes(11);
    assert!(
        fx.due_mandates(wake_at).contains(&mandate),
        "comment by `{expected_by}` during live cycle must wake the mandate"
    );
    let wake_run = fx.cycle_run(&mandate, &format!("{key_prefix}-cycle-2"));
    let wake_brief = fx.begin_cycle(&wake_run, wake_at);
    assert_eq!(wake_brief["cycle_count"], 1, "{wake_brief}");
    assert!(
        wake_brief["wake"]["reasons"]
            .as_array()
            .unwrap()
            .contains(&json!("digest_changed")),
        "wake reason should be digest_changed: {wake_brief}"
    );
    assert!(
        wake_brief["comments_since_last_cycle"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["by"] == expected_by && entry["message"] == message),
        "brief should carry the comment by `{expected_by}`: {wake_brief}"
    );
    fx.checkpoint(&wake_brief, &wake_run);
    fx.finish_cycle(&wake_run);

    // After the wake cycle finishes, the same comment does not wake it again.
    let quiet_at = wake_at + Duration::minutes(11);
    assert!(
        !fx.due_mandates(quiet_at).contains(&mandate),
        "comment by `{expected_by}` must wake the mandate only once"
    );
    let quiet_run = fx.cycle_run(&mandate, &format!("{key_prefix}-cycle-3"));
    let skipped = fx.begin_cycle(&quiet_run, quiet_at);
    assert_eq!(skipped["cycle_count"], 0, "{skipped}");
    assert_eq!(skipped["skip_reason"], "not_due", "{skipped}");
    fx.stop_run(&quiet_run, JobRunState::Success);
}

#[test]
fn operator_cli_comment_during_live_cycle_wakes_mandate_once() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::wake_scope::operator_cli_comment_during_live_cycle_wakes_mandate_once",
    ) {
        return;
    }
    let fx = fixture();
    let message = "Pause the next dispatch until the canary settles.";
    assert_live_cycle_person_comment_wakes_once(
        &fx,
        "operator-cli",
        "operator",
        message,
        |mandate, _| {
            fx.with_tool_env(&[("ORBIT_OPERATOR", Some("1"))], || {
                let cli_runtime = fx.automation_runtime();
                call_cli(
                    &cli_runtime,
                    "orbit.task.update",
                    json!({"id": mandate, "comment": message}),
                )
                .unwrap();
            });
        },
    );
}

#[test]
fn orbit_actor_cli_comment_during_live_cycle_wakes_mandate_once() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::wake_scope::orbit_actor_cli_comment_during_live_cycle_wakes_mandate_once",
    ) {
        return;
    }
    let fx = fixture();
    let message = "Check the failing migration first.";
    assert_live_cycle_person_comment_wakes_once(
        &fx,
        "orbit-actor-cli",
        "alice",
        message,
        |mandate, _| {
            fx.with_tool_env(&[("ORBIT_ACTOR", Some("alice"))], || {
                let cli_runtime = fx.automation_runtime();
                call_cli(
                    &cli_runtime,
                    "orbit.task.update",
                    json!({"id": mandate, "comment": message}),
                )
                .unwrap();
            });
        },
    );
}

#[test]
fn dashboard_author_comment_during_live_cycle_wakes_mandate_once() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::wake_scope::dashboard_author_comment_during_live_cycle_wakes_mandate_once",
    ) {
        return;
    }
    let fx = fixture();
    let message = "Prioritize the release blocker over the cleanup PR.";
    assert_live_cycle_person_comment_wakes_once(
        &fx,
        "dashboard-author",
        "alice",
        message,
        |mandate, _| {
            let dashboard = orbit_core::composition::core_for_session(
                fx.runtime.clone(),
                orbit_core::app::Session::new(true),
            );
            task::exec(
                &dashboard,
                task::Command::dashboard(task::DashboardWrite {
                    verb: "comment",
                    target_id: Some(mandate.to_string()),
                    caller: Some("dashboard-session".into()),
                    role: None,
                    model: None,
                    detail: json!({}),
                    origin: Default::default(),
                    action: task::DashboardAction::Comment {
                        id: mandate.to_string(),
                        message: message.to_string(),
                        author: "alice".to_string(),
                    },
                }),
            )
            .unwrap();
        },
    );
}

#[test]
fn dashboard_comment_in_agent_or_managed_run_env_wakes_mandate_once() {
    use orbit_types::identity::RecordActorKind;

    if !crate::dispatch_admission::isolated(
        "resident_cycle::wake_scope::dashboard_comment_in_agent_or_managed_run_env_wakes_mandate_once",
    ) {
        return;
    }
    let fx = fixture();
    let dashboard_for = |overrides: &[(&str, Option<&str>)]| {
        let env = fx.with_tool_env(overrides, orbit_common::Env::capture);
        let rt = orbit_core::test_support::with_runtime_env(fx.runtime.clone(), env);
        let ambient = rt.host().local_record_actor();
        let core =
            orbit_core::composition::core_for_session(rt, orbit_core::app::Session::new(true));
        (core, ambient)
    };
    let post_comment = |core: &orbit_core::Core, mandate: &str, author: &str, message: &str| {
        task::exec(
            core,
            task::Command::dashboard(task::DashboardWrite {
                verb: "comment",
                target_id: Some(mandate.to_string()),
                caller: Some("dashboard-session".into()),
                role: None,
                model: None,
                detail: json!({}),
                origin: Default::default(),
                action: task::DashboardAction::Comment {
                    id: mandate.to_string(),
                    message: message.to_string(),
                    author: author.to_string(),
                },
            }),
        )
        .unwrap();
    };

    for (case, author) in [
        ("agent-default", "human"),
        ("agent-named", "alice"),
        ("managed-default", "human"),
        ("managed-named", "alice"),
    ] {
        let message = format!("Dashboard note ({case}).");
        let observed_actor = std::cell::RefCell::new(None);
        assert_live_cycle_person_comment_wakes_once(
            &fx,
            &format!("dashboard-env-{case}"),
            author,
            &message,
            |mandate, run| {
                let (dashboard, ambient) = if case.starts_with("agent-") {
                    let (core, ambient) = dashboard_for(&[
                        ("ORBIT_AGENT_NAME", Some("claude")),
                        ("ORBIT_AGENT_MODEL", Some("claude-sonnet-4")),
                    ]);
                    assert_eq!(ambient.actor_kind, RecordActorKind::AgentSession, "{case}");
                    (core, ambient)
                } else {
                    let (core, ambient) = dashboard_for(&[
                        ("ORBIT_MANAGED_RUN_CONTEXT", Some("1")),
                        ("ORBIT_RUN_ID", Some(run)),
                    ]);
                    assert_eq!(ambient.actor_kind, RecordActorKind::JobRun, "{case}");
                    assert_eq!(ambient.job_run_id.as_deref(), Some(run), "{case}");
                    (core, ambient)
                };
                let _ = ambient;
                post_comment(&dashboard, mandate, author, &message);
                let actor = task::get_task_comments(fx.runtime.stored(), mandate)
                    .unwrap()
                    .into_iter()
                    .find(|comment| comment.message == message)
                    .and_then(|comment| comment.actor.map(|actor| *actor));
                *observed_actor.borrow_mut() = actor;
            },
        );
        let actor = observed_actor
            .into_inner()
            .expect("dashboard comment must carry structured actor");
        assert_eq!(actor.actor_kind, RecordActorKind::Human, "{case}");
        assert_eq!(actor.label, author, "{case}");
        assert_eq!(actor.job_run_id, None, "{case}");
    }

    // Non-human / program-attributed labels must not receive RecordActorKind::Human
    // or wake a live cycle regardless of the server's ambient environment.
    let t0 = Utc::now();
    for (env_case, env_kind) in [
        ("agent", RecordActorKind::AgentSession),
        ("managed", RecordActorKind::JobRun),
        ("human", RecordActorKind::Human),
    ] {
        for (index, label) in [
            "system",
            "task-pilot",
            "codex",
            "agent",
            "workflow",
            "unknown",
            "unidentified",
            "program:weekly-drain",
            "human:",
            "human:   ",
        ]
        .into_iter()
        .enumerate()
        {
            let (_, mandate) = fx.watched_mandate(&format!("Dash non-human {env_case} {index}"));
            let (run, brief) =
                fx.start_cycle(&mandate, &format!("dash-nonhuman-{env_case}-{index}"), t0);
            let (dashboard, ambient) = match env_case {
                "agent" => dashboard_for(&[
                    ("ORBIT_AGENT_NAME", Some("claude")),
                    ("ORBIT_AGENT_MODEL", Some("claude-sonnet-4")),
                ]),
                "managed" => dashboard_for(&[
                    ("ORBIT_MANAGED_RUN_CONTEXT", Some("1")),
                    ("ORBIT_RUN_ID", Some(&run)),
                ]),
                _ => dashboard_for(&[("ORBIT_ACTOR", Some("human:daniel"))]),
            };
            assert_eq!(ambient.actor_kind, env_kind, "{env_case}/{label}");
            let message = format!("Non-human dashboard note {env_case} {index}.");
            post_comment(&dashboard, &mandate, label, &message);
            let stored = task::get_task_comments(fx.runtime.stored(), &mandate)
                .unwrap()
                .into_iter()
                .find(|comment| comment.message == message)
                .expect("comment should be persisted");
            let actor = stored.actor.as_deref().expect("comment should carry actor");
            assert_ne!(
                actor.actor_kind,
                RecordActorKind::Human,
                "dashboard comment by `{label}` under `{env_case}` env must not be Human: {actor:?}"
            );
            fx.checkpoint(&brief, &run);
            fx.finish_cycle(&run);
            let later = t0 + Duration::minutes(11);
            assert!(
                !fx.due_mandates(later).contains(&mandate),
                "dashboard comment by `{label}` under `{env_case}` env must not wake live cycle"
            );
        }
    }
}

#[test]
fn cycle_own_and_other_program_comments_during_live_cycle_do_not_wake() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::wake_scope::cycle_own_and_other_program_comments_during_live_cycle_do_not_wake",
    ) {
        return;
    }
    let fx = fixture();
    let t0 = Utc::now();
    let check_not_due = |mandate: &str, run: &str, brief: &Value, label: &str| {
        fx.checkpoint(brief, run);
        fx.finish_cycle(run);
        let later = t0 + Duration::minutes(11);
        assert!(
            !fx.due_mandates(later).contains(&mandate.to_string()),
            "{label} during live cycle must not wake the mandate"
        );
    };

    // 1. The live cycle's own plain comment with a model.
    let (_, own_with_model) = fx.watched_mandate("Cycle own with model");
    let (run, brief) = fx.start_cycle(&own_with_model, "own-model-1", t0);
    fx.update_in_cycle(
        &run,
        json!({"id": own_with_model, "comment": "Working note.", "model": "codex"}),
    )
    .unwrap();
    check_not_due(&own_with_model, &run, &brief, "cycle own comment (model)");

    // 2. The live cycle's own plain comment without a model argument.
    let (_, own_bare) = fx.watched_mandate("Cycle own without model");
    let (run, brief) = fx.start_cycle(&own_bare, "own-bare-1", t0);
    fx.update_in_cycle(
        &run,
        json!({"id": own_bare, "comment": "Working note without model."}),
    )
    .unwrap();
    check_not_due(&own_bare, &run, &brief, "cycle own comment (no model)");

    // 3. Another agent session commenting during the live cycle.
    let (_, other_agent) = fx.watched_mandate("Other agent session");
    let (run, brief) = fx.start_cycle(&other_agent, "other-agent-1", t0);
    fx.agent_call(
        "orbit.task.update",
        json!({"id": other_agent, "comment": "External agent note.", "model": "claude"}),
    )
    .unwrap();
    check_not_due(&other_agent, &run, &brief, "other agent session comment");

    // 4. Another (non-resident) job run commenting during the live cycle.
    let (_, other_run_mandate) = fx.watched_mandate("Other job run");
    let (run, brief) = fx.start_cycle(&other_run_mandate, "other-run-1", t0);
    let KeyedJobRunAdmission::Admitted(other_run) = fx
        .jobs
        .insert_automation_job_run(
            "task_pr_pipeline",
            json!({"task_ids": [other_run_mandate]}),
            "unrelated-job-run",
        )
        .unwrap()
    else {
        panic!("unrelated job run should admit");
    };
    fx.as_cycle_agent(&other_run.run_id, || {
        fx.agent_call(
            "orbit.task.update",
            json!({"id": other_run_mandate, "comment": "Another run note.", "model": "codex"}),
        )
        .unwrap();
    });
    fx.stop_run(&other_run.run_id, JobRunState::Success);
    check_not_due(&other_run_mandate, &run, &brief, "other job run comment");

    // 5. Automation routines (`system`, `task-pilot`) and non-person labels
    // (`humanoid-bot`, `human:`).
    for (index, label) in ["system", "task-pilot", "humanoid-bot", "human:"]
        .into_iter()
        .enumerate()
    {
        let (_, mandate) = fx.watched_mandate(&format!("Program label {index}"));
        let (run, brief) = fx.start_cycle(&mandate, &format!("program-label-{index}"), t0);
        task::update_task_as_human(
            &fx.runtime,
            &mandate,
            TaskUpdateParams {
                comment: Some(format!("Program note {index}.")),
                ..Default::default()
            },
            label.into(),
        )
        .unwrap();
        check_not_due(&mandate, &run, &brief, &format!("comment by `{label}`"));
    }

    // 6. Unidentified MCP session (origin_session_id, no model/provider) during the live cycle.
    let (_, unknown_mcp) = fx.watched_mandate("Unknown MCP session");
    let (run, brief) = fx.start_cycle(&unknown_mcp, "unknown-mcp-1", t0);
    let mcp_session = ToolSessionContext {
        effective_capabilities: [McpCapability::Agent].into(),
        origin_session_id: Some("mcp-session-anon".into()),
        ..Default::default()
    };
    dispatch_tool(
        &fx.runtime,
        "orbit.task.update",
        json!({"id": unknown_mcp, "comment": "Unidentified MCP note."}),
        ToolEntryPoint::Mcp,
        mcp_session,
    )
    .unwrap();
    check_not_due(&unknown_mcp, &run, &brief, "unidentified MCP session");
}

#[test]
fn human_label_requires_non_empty_user_and_includes_operator() {
    use orbit_core::runtime::record_actor::{actor_for_label, is_human_label};
    use orbit_types::identity::RecordActorKind;

    assert!(is_human_label("human"));
    assert!(is_human_label("operator"));
    assert!(is_human_label("human:daniel"));
    assert!(!is_human_label("human:"));
    assert!(!is_human_label("human:   "));
    assert!(!is_human_label("humanoid-bot"));
    assert!(!is_human_label("codex"));
    assert!(!is_human_label("system"));

    assert_eq!(actor_for_label("human").actor_kind, RecordActorKind::Human);
    assert_eq!(
        actor_for_label("operator").actor_kind,
        RecordActorKind::Human
    );
    assert_eq!(
        actor_for_label("human:daniel").actor_kind,
        RecordActorKind::Human
    );
    assert_eq!(
        actor_for_label("human:").actor_kind,
        RecordActorKind::Unknown
    );
    assert_eq!(
        actor_for_label("human:   ").actor_kind,
        RecordActorKind::Unknown
    );
}
