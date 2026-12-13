use super::*;

fn seat_shift(fx: &Fixture, deadline: DateTime<Utc>, watched: &[String]) -> String {
    let id = fx.add_task(TaskAddParams {
        title: "Resident shift".into(),
        tags: vec!["resident".into()],
        ..Default::default()
    });
    let workspace = fx.runtime.workspace_id().unwrap();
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
        fx.runtime.run(),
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
        fx.runtime.run(),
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

    let expired =
        resident::expire_resident_mandates_past_deadline(fx.runtime.run(), deadline).unwrap();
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
    resident::expire_resident_mandates_past_deadline(fx.runtime.run(), deadline).unwrap();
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
    resident::expire_resident_mandates_past_deadline(fx.runtime.run(), deadline).unwrap();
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
