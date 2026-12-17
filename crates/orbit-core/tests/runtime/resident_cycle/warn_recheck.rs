//! ORB-34696: a resident restated "tag v0.4.0" as an open warn for 17 cycles
//! after the operator had cut the tag, because nothing told it to look again.
//! The brief now lists each open warn the mandate posted, with the current
//! status of any task its evidence names, and a cycle that re-reads a warn's
//! condition and finds it met closes the warn instead of restating it.

use orbit_types::record::resident_notice_key_prefix;

use super::*;

/// One cycle number `index`, woken by an operator comment: `act` runs as the
/// cycle's agent with the brief and returns the checkpoint's `warn` actions
/// as `(subject, ref)`. Returns the brief.
fn cycle(
    fx: &Fixture,
    mandate: &str,
    index: i64,
    act: impl FnOnce(&Value) -> Vec<(String, String)>,
) -> Value {
    fx.update_task(
        mandate,
        TaskUpdateParams {
            comment: Some(format!("Operator note {index}.")),
            ..Default::default()
        },
    );
    let run = fx.cycle_run(mandate, &format!("warn-recheck-{index}"));
    let brief = fx.begin_cycle(&run, Utc::now() + Duration::hours(3 * index));
    let warns = fx.as_cycle_agent(&run, || act(&brief));
    let prefix = brief["action_key_prefix"].as_str().unwrap().to_string();
    let actions: Vec<Value> = warns
        .iter()
        .enumerate()
        .map(|(position, (subject, reference))| {
            json!({"key": format!("{prefix}{}", position + 1), "kind": "warn",
                   "subject": subject, "result": "ok", "ref": reference})
        })
        .collect();
    fx.write_checkpoint(
        &brief,
        &run,
        json!({"actions": actions, "outcome": "progress"}),
    );
    fx.finish_cycle(&run);
    brief
}

/// What the resident cycle procedure asks of a cycle for `brief.open_warns`:
/// re-read each warn's condition, close the warn when it no longer holds,
/// and restate only the warns the read confirms. The condition here is the
/// task the warn's evidence names, still neither done nor archived.
fn recheck(fx: &Fixture, brief: &Value) -> Vec<(String, String)> {
    let mut standing = Vec::new();
    for warn in brief["open_warns"].as_array().unwrap() {
        let key = warn["dedupe_key"].as_str().unwrap().to_string();
        let cleared = warn["evidence"].as_array().unwrap().iter().any(|evidence| {
            evidence["type"] == "task"
                && [json!(TaskStatus::Done), json!(TaskStatus::Archived)]
                    .contains(&evidence["task_status"])
        });
        if cleared {
            fx.agent_call(
                "orbit.notice.close",
                json!({"dedupe_key": key, "reason": "The task it waited on was settled."}),
            )
            .unwrap();
        } else {
            standing.push((key, warn["untrusted_title"].as_str().unwrap().to_string()));
        }
    }
    standing
}

#[test]
fn a_warn_whose_condition_is_met_is_closed_on_the_next_cycle() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::warn_recheck::a_warn_whose_condition_is_met_is_closed_on_the_next_cycle",
    ) {
        return;
    }
    let fx = fixture();
    let cleared_task = fx.task("Superseded by the v2 route");
    let held_task = fx.task("Waits on the operator's scope call");
    let mandate = fx.mandate(&cleared_task);
    let prefix = resident_notice_key_prefix(&mandate);
    let warn = |task: &str| {
        (
            format!("{prefix}warn:{}", task.to_ascii_lowercase()),
            format!("Decide: drop {task}"),
        )
    };
    let (cleared_key, cleared_ask) = warn(&cleared_task);
    let (held_key, held_ask) = warn(&held_task);

    // Cycle 1 posts both warns, each citing the task its condition is about.
    let first = cycle(&fx, &mandate, 1, |brief| {
        assert_eq!(brief["open_warns"], json!([]), "{brief}");
        for (task, (key, ask)) in [
            (&cleared_task, (&cleared_key, &cleared_ask)),
            (&held_task, (&held_key, &held_ask)),
        ] {
            fx.agent_call(
                "orbit.notice.post",
                json!({"kind": "warn", "title": ask, "dedupe_key": key,
                       "evidence": [{"type": "task", "value": task}]}),
            )
            .unwrap();
        }
        vec![
            (cleared_key.clone(), cleared_ask.clone()),
            (held_key.clone(), held_ask.clone()),
        ]
    });
    assert_eq!(first["open_warns"], json!([]));

    // The operator settles one condition: the task is archived.
    fx.update_task(
        &cleared_task,
        TaskUpdateParams {
            status: Some(TaskStatus::Archived),
            ..Default::default()
        },
    );

    // The next cycle's brief carries both warns with each task's status now;
    // the cycle closes the one whose condition is met and restates the other.
    let second = cycle(&fx, &mandate, 2, |brief| recheck(&fx, brief));
    let listed = second["open_warns"].as_array().unwrap();
    assert_eq!(listed.len(), 2, "{second}");
    let entry = |key: &str| {
        listed
            .iter()
            .find(|warn| warn["dedupe_key"] == key)
            .unwrap_or_else(|| panic!("{key} in {second}"))
            .clone()
    };
    assert_eq!(
        entry(&cleared_key)["evidence"],
        json!([{"type": "task", "value": cleared_task,
                "task_status": json!(TaskStatus::Archived)}])
    );
    assert_eq!(entry(&cleared_key)["untrusted_title"], cleared_ask.as_str());
    assert_eq!(
        entry(&held_key)["evidence"][0]["task_status"],
        json!(
            task::get_task(fx.runtime.stored(), &held_task)
                .unwrap()
                .status
        )
    );

    // The closed warn is gone from the following brief and no longer
    // restated; the one whose condition still holds stays.
    let third = cycle(&fx, &mandate, 3, |brief| recheck(&fx, brief));
    let open: Vec<&Value> = third["open_warns"]
        .as_array()
        .unwrap()
        .iter()
        .map(|warn| &warn["dedupe_key"])
        .collect();
    assert_eq!(open, vec![&json!(held_key)], "{third}");
    let standing: Vec<&Value> = third["standing_warns"]
        .as_array()
        .unwrap()
        .iter()
        .map(|warn| &warn["subject"])
        .collect();
    assert_eq!(standing, vec![&json!(held_key)], "{third}");
    let closed_id = entry(&cleared_key)["id"].clone();
    let quoted = third["notices"]
        .as_array()
        .unwrap()
        .iter()
        .find(|notice| notice["id"] == closed_id)
        .unwrap_or_else(|| panic!("the closed warn is still quoted: {third}"));
    assert_eq!(quoted["status"], "closed", "{quoted}");
}

/// Replay the same asks across cycles, then settle them while paused. The
/// decision holder can differ from the task and PR cited for context.
#[test]
fn reconcile_warning_applications_without_a_cycle() {
    use orbit_types::task::{
        DECISION_ANSWERED_EVENT, DECISION_REQUESTED_EVENT, DecisionAnswer, DecisionBinding,
        DecisionGate, DecisionRequest,
    };
    if !crate::dispatch_admission::isolated(
        "resident_cycle::warn_recheck::reconcile_warning_applications_without_a_cycle",
    ) {
        return;
    }
    let fx = fixture();
    let (context, mandate) = fx.watched_mandate("Recover a held delivery");
    let mut asks = Vec::new();
    for state in ["applied", "failed", "open", "choice"] {
        let holder = fx.task(&format!("Review delivery {state}"));
        let mut answer = DecisionAnswer::plain("1", "Proceed", "Requeue delivery");
        let gate = if state == "choice" {
            DecisionGate::AgentRequest
        } else {
            answer.acts.push(
                serde_json::from_value(json!({
                    "kind":"orbit", "tool":"orbit.task.recover", "input":{"id":context},
                    "reason":"Requeue delivery", "digest":"digest"
                }))
                .unwrap(),
            );
            DecisionGate::ActRequest
        };
        let request = DecisionRequest::new(
            holder.clone(),
            gate,
            vec![answer],
            DecisionBinding::for_task(&task::get_task(fx.runtime.stored(), &holder).unwrap(), None),
            "agent_request".into(),
            Utc::now(),
        );
        fx.append_history(
            &holder,
            DECISION_REQUESTED_EVENT,
            serde_json::to_string(&request).unwrap(),
        );
        let key = format!("{}warn:{state}", resident_notice_key_prefix(&mandate));
        asks.push((state, holder, request.id, key));
    }
    let mut ids = Vec::new();
    let now = Utc::now();
    for index in 1..=2 {
        cycle(&fx, &mandate, index, |_| {
            let mut actions = Vec::new();
            for (state, _, decision, key) in &asks {
                let title = format!("Review delivery {state}");
                let input = json!({
                    "kind": "warn", "title": title, "dedupe_key": key,
                    "body": format!("Observed at cycle {index}"),
                    "evidence": [
                        {"type": "decision", "value": decision},
                        {"type": "task", "value": context},
                        {"type": "pull_request", "value": "#42"}
                    ]
                });
                let reminder = *state == "open";
                let at = if reminder && index == 1 {
                    now - Duration::days(1)
                } else {
                    now
                };
                let post = orbit_core::test_support::with_notice_post_time(at, || {
                    fx.agent_call("orbit.notice.post", input).unwrap()
                });
                let expected = if reminder { index } else { 1 };
                assert_eq!(post["notice"]["reports"]["count"], expected, "{post}");
                if index == 1 {
                    ids.push(post["notice"]["id"].clone());
                }
                actions.push((key.clone(), title));
            }
            actions
        });
    }
    fx.operator_call(
        "orbit.resident.control",
        json!({"task_id":mandate,"action":"pause","reason":"Operator handoff"}),
    );
    for (state, holder, id, _) in &asks {
        if *state == "open" {
            continue;
        }
        let mut resolution = json!({"request_id":id, "answer_id":"1", "answered_by":"human",
            "answered_at":Utc::now()});
        if *state != "choice" {
            resolution["act_apply"] = json!({"rows":[{"tool":"orbit.task.recover","digest":"digest",
                "state":state,"finished_at":Utc::now()}]});
        }
        fx.append_history(holder, DECISION_ANSWERED_EVENT, resolution.to_string());
    }
    let count = fx.comment_count(&mandate);
    for _ in 0..2 {
        orbit_core::app::notice::run_notice_closure_tick(&fx.runtime).unwrap();
        for ((state, ..), id) in asks.iter().zip(&ids) {
            let shown = fx.operator_call("orbit.notice.show", json!({"id":id}));
            let notice = &shown["notice"];
            match *state {
                "failed" => {
                    assert_eq!(notice["status"], "open");
                    assert_eq!(notice["revision"], 2);
                    assert!(notice["body"].as_str().unwrap().contains("failed"));
                }
                "open" => {
                    assert_eq!(notice["status"], "open");
                    assert_eq!(notice["revision"], 2);
                }
                _ => assert_eq!(
                    notice["closed"]["cause"], "resident_warning_resolved",
                    "{shown}"
                ),
            }
        }
    }
    assert_eq!(count, fx.comment_count(&mandate));
    let metrics = resident::resident_metrics(&fx.runtime, Some(&mandate), None, None).unwrap();
    assert_eq!(
        metrics["totals"]["warnings"],
        json!({"actions":8,"unique_issues":4})
    );
    fx.operator_call(
        "orbit.resident.control",
        json!({
            "task_id": mandate, "action": "resume", "reason": "Inspect remaining asks"
        }),
    );
    cycle(&fx, &mandate, 3, |brief| {
        assert_eq!(brief["standing_warns"].as_array().unwrap().len(), 2);
        assert_eq!(brief["open_warns"].as_array().unwrap().len(), 2);
        Vec::new()
    });
}

/// A repost in a new cycle that names an explicit expiry. A changed expiry
/// applies, in either form; a repeat of the expiry the warn already carries
/// stays suppressed.
#[test]
fn a_changed_explicit_expiry_on_a_repost_applies_and_an_unchanged_repeat_stays_suppressed() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::warn_recheck::a_changed_explicit_expiry_on_a_repost_applies_and_an_unchanged_repeat_stays_suppressed",
    ) {
        return;
    }
    let fx = fixture();
    let watched = fx.task("Hold the release window");
    let mandate = fx.mandate(&watched);
    let key = format!(
        "{}warn:release-window",
        resident_notice_key_prefix(&mandate)
    );
    let ask = "Decide the release window";
    let start = Utc::now();
    let at_hours = |hours: i64| start + Duration::hours(hours);
    // (cycle index, when it posts, the expiry request it makes). Each
    // expiry stays in force past the next cycle's post time.
    let steps = [
        (1, at_hours(0), json!({"expires_in_hours": 12})),
        (2, at_hours(1), json!({"expires_in_hours": 3})),
        (3, at_hours(2), json!({"expires_in_hours": 3})),
        (
            4,
            at_hours(3),
            json!({"expires_at": at_hours(9).to_rfc3339()}),
        ),
        (
            5,
            at_hours(4),
            json!({"expires_at": at_hours(9).to_rfc3339()}),
        ),
    ];
    let mut posts = Vec::new();
    for (index, at, expiry) in steps {
        cycle(&fx, &mandate, index, |_| {
            let mut input = json!({"kind": "warn", "title": ask, "dedupe_key": key,
                "evidence": [{"type": "task", "value": watched}]});
            input
                .as_object_mut()
                .unwrap()
                .extend(expiry.as_object().unwrap().clone());
            posts.push(orbit_core::test_support::with_notice_post_time(at, || {
                fx.agent_call("orbit.notice.post", input).unwrap()
            }));
            vec![(key.clone(), ask.to_string())]
        });
    }

    // Created with a 12-hour expiry, shortened to 3 hours from the second
    // cycle, the third cycle repeats that unchanged, then the fourth and
    // fifth cycles move the expiry to an absolute instant nine hours out.
    let expected = [
        (1, at_hours(12), at_hours(0)),
        (1, at_hours(4), at_hours(1)),
        (1, at_hours(4), at_hours(1)),
        (1, at_hours(9), at_hours(3)),
        (1, at_hours(9), at_hours(3)),
    ];
    for (post, (revision, expires, updated)) in posts.iter().zip(expected) {
        assert_eq!(post["notice"]["revision"], json!(revision), "{post}");
        let shown: DateTime<Utc> =
            serde_json::from_value(post["notice"]["expires_at"].clone()).unwrap();
        assert!(
            (shown - expires).num_milliseconds().abs() < 1000,
            "expires {shown}, wanted {expires}: {post}"
        );
        let updated_at: DateTime<Utc> =
            serde_json::from_value(post["notice"]["updated_at"].clone()).unwrap();
        assert!(
            (updated_at - updated).num_milliseconds().abs() < 1000,
            "updated {updated_at}, wanted {updated}: {post}"
        );
    }
}

/// A decision whose application failed makes reconciliation replace the warn's
/// body with intervention guidance. A later cycle that repeats the same ask and
/// expiry stays suppressed, so the guidance, expiry, revision and reports
/// stand; a changed expiry still applies.
#[test]
fn a_repeat_after_a_failed_application_intervention_stays_suppressed() {
    use orbit_types::task::{
        DECISION_ANSWERED_EVENT, DECISION_REQUESTED_EVENT, DecisionAnswer, DecisionBinding,
        DecisionGate, DecisionRequest,
    };
    if !crate::dispatch_admission::isolated(
        "resident_cycle::warn_recheck::a_repeat_after_a_failed_application_intervention_stays_suppressed",
    ) {
        return;
    }
    let fx = fixture();
    let (context, mandate) = fx.watched_mandate("Recover a held delivery");
    let holder = fx.task("Review delivery failed");
    let mut answer = DecisionAnswer::plain("1", "Proceed", "Requeue delivery");
    answer.acts.push(
        serde_json::from_value(json!({
            "kind":"orbit", "tool":"orbit.task.recover", "input":{"id":context},
            "reason":"Requeue delivery", "digest":"digest"
        }))
        .unwrap(),
    );
    let request = DecisionRequest::new(
        holder.clone(),
        DecisionGate::ActRequest,
        vec![answer],
        DecisionBinding::for_task(&task::get_task(fx.runtime.stored(), &holder).unwrap(), None),
        "agent_request".into(),
        Utc::now(),
    );
    fx.append_history(
        &holder,
        DECISION_REQUESTED_EVENT,
        serde_json::to_string(&request).unwrap(),
    );
    let key = format!("{}warn:failed", resident_notice_key_prefix(&mandate));
    let title = "Review delivery failed";
    let start = Utc::now();
    let post = |hours: i64, expiry: Value| {
        let mut input = json!({
            "kind": "warn", "title": title, "dedupe_key": key,
            "body": "Requeue the delivery.",
            "evidence": [
                {"type": "decision", "value": request.id},
                {"type": "task", "value": context}
            ]
        });
        input
            .as_object_mut()
            .unwrap()
            .extend(expiry.as_object().unwrap().clone());
        orbit_core::test_support::with_notice_post_time(start + Duration::hours(hours), || {
            fx.agent_call("orbit.notice.post", input).unwrap()
        })
    };
    let mut first = None;
    cycle(&fx, &mandate, 1, |_| {
        first = Some(post(0, json!({"expires_in_hours": 12})));
        vec![(key.clone(), title.to_string())]
    });
    let first = first.unwrap();
    let id = first["notice"]["id"].clone();
    fx.operator_call(
        "orbit.resident.control",
        json!({"task_id":mandate,"action":"pause","reason":"Operator handoff"}),
    );
    fx.append_history(
        &holder,
        DECISION_ANSWERED_EVENT,
        json!({"request_id":request.id, "answer_id":"1", "answered_by":"human",
            "answered_at":Utc::now(),
            "act_apply":{"rows":[{"tool":"orbit.task.recover","digest":"digest",
                "state":"failed","finished_at":Utc::now()}]}})
        .to_string(),
    );
    orbit_core::app::notice::run_notice_closure_tick(&fx.runtime).unwrap();
    let shown = fx.operator_call("orbit.notice.show", json!({"id":id}));
    let intervened = shown["notice"].clone();
    assert_eq!(intervened["revision"], 2, "{shown}");
    let guidance = intervened["body"].as_str().unwrap().to_string();
    assert!(guidance.contains("failed"), "{shown}");
    fx.operator_call(
        "orbit.resident.control",
        json!({"task_id": mandate, "action": "resume", "reason": "Inspect remaining asks"}),
    );

    // A new cycle an hour later repeats the original ask and expiry.
    let mut repeat = None;
    cycle(&fx, &mandate, 2, |_| {
        repeat = Some(post(1, json!({"expires_in_hours": 12})));
        vec![(key.clone(), title.to_string())]
    });
    let repeat = repeat.unwrap();
    let notice = &repeat["notice"];
    assert_eq!(notice["body"], json!(guidance), "{repeat}");
    assert_eq!(notice["revision"], intervened["revision"], "{repeat}");
    assert_eq!(notice["reports"], intervened["reports"], "{repeat}");
    assert_eq!(notice["expires_at"], intervened["expires_at"], "{repeat}");
    assert_eq!(notice["updated_at"], intervened["updated_at"], "{repeat}");

    // A changed expiry still applies afterwards.
    let mut changed = None;
    cycle(&fx, &mandate, 3, |_| {
        changed = Some(post(2, json!({"expires_in_hours": 3})));
        vec![(key.clone(), title.to_string())]
    });
    let changed = changed.unwrap();
    let expires: DateTime<Utc> =
        serde_json::from_value(changed["notice"]["expires_at"].clone()).unwrap();
    let wanted = start + Duration::hours(5);
    assert!(
        (expires - wanted).num_milliseconds().abs() < 1000,
        "expires {expires}, wanted {wanted}: {changed}"
    );
}
