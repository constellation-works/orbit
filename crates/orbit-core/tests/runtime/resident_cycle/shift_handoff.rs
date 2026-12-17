use super::*;

fn seat_shift(fx: &Fixture, deadline: DateTime<Utc>, watched: &[String]) -> String {
    let id = fx.add_task(TaskAddParams {
        title: "Resident shift".into(),
        tags: vec!["resident".into()],
        ..Default::default()
    });
    let workspace = fx.runtime.base().workspace_id().unwrap();
    let body = json!({
        "schema": "resident.mandate/v1",
        "seat": workspace,
        "goal": "Watch delivery",
        "exit_criteria": ["Hand off open work"],
        "deadline": deadline,
        "workspaces": [workspace],
        "watch": {"tasks": watched},
        "crew": "sol",
        "cadence": {"floor_minutes": 10, "heartbeat_minutes": 60}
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

fn ask(fx: &Fixture, title: &str) -> (String, String) {
    let holder = fx.add_task(TaskAddParams {
        title: title.into(),
        crew: Some("dk".into()),
        ..Default::default()
    });
    let request = orbit_core::adapter::tool_execution::run_tool(
        &fx.runtime,
        "orbit.decision.raise",
        json!({
            "task_id": holder,
            "model": "codex",
            "question": title,
            "options": [
                {"label": "Proceed", "consequence": "Continue the work.", "recommended": true},
                {"label": "Wait", "consequence": "Leave the work pending."}
            ]
        }),
    )
    .unwrap();
    (holder, request["id"].as_str().unwrap().to_string())
}

fn answer(fx: &Fixture, request: &str) {
    task::answer_decision_request_as_human(
        &fx.runtime,
        request,
        "1",
        None,
        "human:daniel".into(),
        Some("cli".into()),
    )
    .unwrap();
}

#[test]
fn routine_shift_handoff_closes_and_wakes_its_successor() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::shift_handoff::routine_shift_handoff_closes_and_wakes_its_successor",
    ) {
        return;
    }
    let fx = fixture();
    let explicit: Vec<_> = (0..199)
        .map(|n| fx.task(&format!("Watched work {n}")))
        .collect();
    let carried = fx.task("Carry this action");
    let over_cap = fx.task("Beyond the watch cap");
    let (holder, request) = ask(&fx, "Which release window?");
    let (resolved_holder, resolved_request) = ask(&fx, "May the test release proceed?");
    let now = Utc::now();
    let deadline = now + Duration::minutes(30);
    let previous = seat_shift(&fx, deadline, &[]);
    let run = fx.cycle_run(&previous, "outgoing");
    let brief = fx.begin_cycle(&run, now);
    let action = |subject: &str| {
        fx.as_cycle_agent(&run, || {
            fx.agent_call(
                "orbit.task.update",
                json!({"id": subject, "comment": "Checked.", "model": "codex"}),
            )
            .unwrap();
        });
        let row = fx.latest_action_row(&previous, brief["cycle"].as_str().unwrap());
        json!({"key": row.key, "kind": row.tool, "subject": subject, "result": "ok", "ref": null})
    };
    fx.write_checkpoint(
        &brief,
        &run,
        json!({
            "actions": [action(&carried), action(&over_cap)],
            "next_wake": {"reason": "planned", "not_before": now + Duration::minutes(15)}
        }),
    );
    fx.finish_cycle(&run);

    let run = fx.cycle_run(&previous, "outgoing-last");
    let brief = fx.begin_cycle(&run, now + Duration::minutes(20));
    let wake = json!({"reason": "verify rollout", "not_before": deadline + Duration::minutes(15)});
    fx.write_checkpoint(
        &brief,
        &run,
        json!({
            "notes": "Rollout is ready.\nWatch the next release window.",
            "next_wake": wake,
            "requests": [
                {"id": "window", "decision_request": request, "task": holder, "blocking": false},
                {
                    "id": "approval", "decision_request": resolved_request,
                    "task": resolved_holder, "blocking": true,
                }
            ]
        }),
    );
    fx.finish_cycle(&run);
    answer(&fx, &resolved_request);

    let expired = resident::expire_resident_mandates_past_deadline(&fx.runtime, deadline).unwrap();
    assert_eq!(expired.as_slice(), std::slice::from_ref(&previous));
    let assignment = task::get_task(fx.runtime.stored(), &previous).unwrap();
    assert_eq!(assignment.status, TaskStatus::Archived);
    assert!(assignment.execution_summary.contains("Rollout is ready."));
    let stop_note: Value = task::get_task_history(fx.runtime.stored(), &previous)
        .unwrap()
        .iter()
        .rev()
        .filter(|entry| entry.event == "resident_control")
        .filter_map(|entry| entry.note.as_deref())
        .find_map(|note| serde_json::from_str(note).ok())
        .expect("deadline stop history note");
    assert_eq!(stop_note["stop_cause"], "deadline", "{stop_note}");
    let attention = fx.operator_call("orbit.attention", json!({"kind": "review_waiting"}));
    assert!(
        attention["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item["refs"]["task_id"] != previous),
        "{attention}",
    );
    let digested = fx.operator_call("orbit.resident.digest", json!({"since": "1d"}));
    let handoffs = digested["shift_handoffs"].as_array().unwrap();
    assert_eq!(handoffs.len(), 1, "{digested}");
    assert_eq!(handoffs[0]["mandate"], previous);
    assert_eq!(handoffs[0]["notes"], "Rollout is ready.");

    let successor = seat_shift(&fx, deadline + Duration::days(1), &explicit);
    let run = fx.cycle_run(&successor, "incoming");
    let brief = fx.begin_cycle(&run, deadline);
    let handoff = &brief["shift_handoff"];
    assert_eq!(handoff["mandate"], previous, "{brief}");
    assert_eq!(
        handoff["notes"],
        "Rollout is ready.\nWatch the next release window."
    );
    assert_eq!(handoff["next_wake"], wake);
    assert_eq!(
        handoff["requests"].as_array().unwrap().len(),
        1,
        "{handoff}"
    );
    assert_eq!(handoff["requests"][0]["id"], request);
    assert_eq!(handoff["requests"][0]["state"], "open");
    assert_eq!(handoff["watched_tasks"], json!([carried]));
    let wake_items = brief["authority"]["wake_items"].as_object().unwrap();
    assert!(wake_items.contains_key(&format!("task:{carried}")));
    assert!(!wake_items.contains_key(&format!("task:{over_cap}")));
    fx.checkpoint(&brief, &run);
    fx.finish_cycle(&run);

    let after_floor = deadline + Duration::minutes(11);
    assert!(!fx.due_mandates(after_floor).contains(&successor));
    answer(&fx, &request);
    assert!(fx.due_mandates(after_floor).contains(&successor));
    let next = fx.cycle_run(&successor, "decision-answer");
    let brief = fx.begin_cycle(&next, after_floor);
    assert_eq!(
        brief["wake"]["reasons"],
        json!(["digest_changed"]),
        "{brief}"
    );
    assert!(brief.get("shift_handoff").is_none(), "{brief}");
    let answer = brief["open_requests"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["id"] == request)
        .unwrap();
    assert_eq!(answer["state"], "answered");
    assert_eq!(answer["answer_id"], "1");
    fx.checkpoint(&brief, &next);
    fx.finish_cycle(&next);
}

#[test]
fn exceptional_shift_handoffs_wait_in_review() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::shift_handoff::exceptional_shift_handoffs_wait_in_review",
    ) {
        return;
    }
    let fx = fixture();
    let now = Utc::now();
    let deadline = now + Duration::minutes(20);
    let (holder, request) = ask(&fx, "Which dependency may we remove?");
    let blocked = seat_shift(&fx, deadline, &[]);
    let run = fx.cycle_run(&blocked, "blocking-request");
    let brief = fx.begin_cycle(&run, now);
    fx.write_checkpoint(
        &brief,
        &run,
        json!({
            "requests": [{
                "id": "dependency", "decision_request": request, "task": holder, "blocking": true,
            }]
        }),
    );
    fx.finish_cycle(&run);
    resident::expire_resident_mandates_past_deadline(&fx.runtime, deadline).unwrap();
    assert_eq!(
        task::get_task(fx.runtime.stored(), &blocked)
            .unwrap()
            .status,
        TaskStatus::Review
    );

    let incomplete = seat_shift(&fx, deadline, &[]);
    let run = fx.cycle_run(&incomplete, "incomplete-cycle");
    fx.begin_cycle(&run, now);
    // Expiry with a live cycle waits for finalize to write its checkpoint.
    resident::expire_resident_mandates_past_deadline(&fx.runtime, deadline).unwrap();
    assert_eq!(
        task::get_task(fx.runtime.stored(), &incomplete)
            .unwrap()
            .status,
        TaskStatus::InProgress
    );
    fx.finish_cycle(&run);
    assert_eq!(
        task::get_task(fx.runtime.stored(), &incomplete)
            .unwrap()
            .status,
        TaskStatus::Review
    );

    let stopped = seat_shift(&fx, deadline, &[]);
    fx.operator_call(
        "orbit.resident.control",
        json!({
            "task_id": stopped, "action": "stop", "reason": "Operator ended this shift"
        }),
    );
    assert_eq!(
        task::get_task(fx.runtime.stored(), &stopped)
            .unwrap()
            .status,
        TaskStatus::Review
    );

    let deadline_prefixed_human = seat_shift(&fx, deadline, &[]);
    fx.operator_call(
        "orbit.resident.control",
        json!({
            "task_id": deadline_prefixed_human,
            "action": "stop",
            "reason": "deadline: operator ended this shift early"
        }),
    );
    assert_eq!(
        task::get_task(fx.runtime.stored(), &deadline_prefixed_human)
            .unwrap()
            .status,
        TaskStatus::Review
    );
    let human_stop_note: Value =
        task::get_task_history(fx.runtime.stored(), &deadline_prefixed_human)
            .unwrap()
            .iter()
            .rev()
            .filter(|entry| entry.event == "resident_control")
            .filter_map(|entry| entry.note.as_deref())
            .find_map(|note| serde_json::from_str(note).ok())
            .expect("human stop history note");
    assert!(
        human_stop_note.get("stop_cause").is_none(),
        "manual stop omits stop_cause: {human_stop_note}"
    );
}

fn cleared_cycle_count(fx: &Fixture, task_id: &str) -> usize {
    task::get_task_history(fx.runtime.stored(), task_id)
        .unwrap()
        .iter()
        .filter(|entry| {
            matches!(
                orbit_types::workflow::ResidentCycleChange::from_entry(entry),
                Some(Ok(orbit_types::workflow::ResidentCycleChange::Cleared))
            )
        })
        .count()
}

#[test]
fn dead_seated_cycle_past_deadline_settles_once_and_preserves_handoffs() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::shift_handoff::dead_seated_cycle_past_deadline_settles_once_and_preserves_handoffs",
    ) {
        return;
    }
    let fx = fixture();
    let now = Utc::now();
    let deadline = now + Duration::minutes(30);

    // 1. Dead seated cycle WITH a clean checkpoint crossing its deadline before
    //    expiry processing: settles once to `archived`, returns `handoff_settled`,
    //    and removes its dead checkout.
    let archived_shift = seat_shift(&fx, deadline, &[]);
    let dead_clean = fx.cycle_run(&archived_shift, "dead-clean-seated");
    let brief = fx.begin_cycle(&dead_clean, now);
    let wt_clean = fx.worktree_path(&brief, "dead-clean-seated");
    assert!(wt_clean.exists(), "cycle created its worktree");
    fx.write_checkpoint(&brief, &dead_clean, json!({"notes": "Clean before crash."}));
    fx.stop_run(&dead_clean, JobRunState::Failed);

    let recovery = fx.cycle_run(&archived_shift, "dead-clean-recovery");
    let skipped = fx.begin_cycle(&recovery, deadline + Duration::minutes(1));
    assert_eq!(skipped["cycle_count"], 0, "{skipped}");
    assert_eq!(skipped["skip_reason"], "handoff_settled", "{skipped}");
    assert_eq!(skipped["handoff"], "archived", "{skipped}");
    assert!(skipped.get("worktree_removal_error").is_none(), "{skipped}");
    assert_eq!(fx.task_status(&archived_shift), TaskStatus::Archived);
    assert_eq!(cleared_cycle_count(&fx, &archived_shift), 1);
    assert!(
        !wt_clean.exists(),
        "recovery settlement must remove the dead cycle's checkout"
    );

    // 2. Dead seated cycle WITHOUT a checkpoint crossing its deadline before
    //    expiry processing: synthesizes incomplete checkpoint, settles once to
    //    `review`, returns `handoff_settled`, and attempts checkout removal
    //    (reporting `worktree_removal_error` when the checkout is locked).
    let incomplete_shift = seat_shift(&fx, deadline, &[]);
    let dead_incomplete = fx.cycle_run(&incomplete_shift, "dead-incomplete-seated");
    let brief = fx.begin_cycle(&dead_incomplete, now);
    let wt_locked = fx.worktree_path(&brief, "dead-incomplete-seated");
    fx.lock_worktree(&wt_locked, "keep for assertion", "dead-incomplete-seated");
    fx.stop_run(&dead_incomplete, JobRunState::Failed);

    let recovery = fx.cycle_run(&incomplete_shift, "dead-incomplete-recovery");
    let skipped = fx.begin_cycle(&recovery, deadline + Duration::minutes(1));
    assert_eq!(skipped["cycle_count"], 0, "{skipped}");
    assert_eq!(skipped["skip_reason"], "handoff_settled", "{skipped}");
    assert_eq!(skipped["handoff"], "review", "{skipped}");
    assert!(
        skipped["worktree_removal_error"].as_str().is_some(),
        "locked checkout must surface worktree_removal_error: {skipped}"
    );
    assert_eq!(fx.task_status(&incomplete_shift), TaskStatus::Review);
    assert_eq!(cleared_cycle_count(&fx, &incomplete_shift), 1);
    fx.assert_worktree_listed(&wt_locked, "dead-incomplete-seated");

    // 3. Stale-cycle protection stays intact while a live cycle owns the lease.
    let active_shift = seat_shift(&fx, deadline, &[]);
    let live_run = fx.cycle_run(&active_shift, "stale-guard-live");
    let live_brief = fx.begin_cycle(&live_run, now);
    let stale_err =
        resident::set_resident_live_cycle(&fx.runtime, &active_shift, Some("rcy-mismatched"), None)
            .expect_err("clearing a mismatched lease must be refused")
            .to_string();
    assert!(stale_err.contains("resident_cycle_stale"), "{stale_err}");
    assert_eq!(cleared_cycle_count(&fx, &active_shift), 0);

    // 4. Ordinary `handoff` checkpoint in `finish`: clears once and settles to `review`.
    fx.write_checkpoint(
        &live_brief,
        &live_run,
        json!({"outcome": "handoff", "notes": "Finished before deadline."}),
    );
    let finished = resident::finish_resident_cycle(&fx.runtime, &live_run).unwrap();
    fx.stop_run(&live_run, JobRunState::Success);
    assert_eq!(finished["finalized"], true, "{finished}");
    assert_eq!(finished["handoff"], "review", "{finished}");
    assert_eq!(fx.task_status(&active_shift), TaskStatus::Review);
    assert_eq!(cleared_cycle_count(&fx, &active_shift), 1);

    // 5. Ordinary `handoff` checkpoint from a dead predecessor in `begin` (before
    //    deadline): clears once, removes its checkout and settles to `review`.
    let dead_handoff_shift = seat_shift(&fx, deadline + Duration::hours(2), &[]);
    let dead_handoff_run = fx.cycle_run(&dead_handoff_shift, "dead-ordinary-handoff");
    let brief = fx.begin_cycle(&dead_handoff_run, now);
    let wt_handoff = fx.worktree_path(&brief, "dead-ordinary-handoff");
    assert!(wt_handoff.exists());
    fx.write_checkpoint(
        &brief,
        &dead_handoff_run,
        json!({"outcome": "handoff", "notes": "Handing off before crash."}),
    );
    fx.stop_run(&dead_handoff_run, JobRunState::Failed);

    let recovery = fx.cycle_run(&dead_handoff_shift, "dead-ordinary-handoff-recovery");
    let skipped = fx.begin_cycle(&recovery, now + Duration::minutes(15));
    assert_eq!(skipped["cycle_count"], 0, "{skipped}");
    assert_eq!(skipped["skip_reason"], "handoff_settled", "{skipped}");
    assert_eq!(skipped["handoff"], "review", "{skipped}");
    assert_eq!(fx.task_status(&dead_handoff_shift), TaskStatus::Review);
    assert_eq!(cleared_cycle_count(&fx, &dead_handoff_shift), 1);
    assert!(!wt_handoff.exists());

    // 6. Seated cycle finishing cleanly past its deadline in `finish`: settles to `archived`.
    let finish_past_deadline = seat_shift(&fx, now - Duration::minutes(1), &[]);
    let past_run = fx.cycle_run(&finish_past_deadline, "finish-past-deadline");
    let brief = fx.begin_cycle(&past_run, now - Duration::minutes(10));
    fx.write_checkpoint(
        &brief,
        &past_run,
        json!({"notes": "Clean finish past deadline."}),
    );
    let finished = resident::finish_resident_cycle(&fx.runtime, &past_run).unwrap();
    fx.stop_run(&past_run, JobRunState::Success);
    assert_eq!(finished["finalized"], true, "{finished}");
    assert_eq!(finished["handoff"], "archived", "{finished}");
    assert_eq!(fx.task_status(&finish_past_deadline), TaskStatus::Archived);
    assert_eq!(cleared_cycle_count(&fx, &finish_past_deadline), 1);
}
