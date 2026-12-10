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
