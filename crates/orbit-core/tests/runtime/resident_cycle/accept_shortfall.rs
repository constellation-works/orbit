//! A cycle holding `accept_shortfall` completes a landed task that completion
//! held in review on partly met criteria, and the move records each
//! acceptance under the cycle's ledger key. Anything short of that is the
//! operator's: an unlanded delivery, an unmet criterion, a missing reason,
//! an excluded tag, or a cycle without the right.

use orbit_core::app::task;
use orbit_types::task::TaskStatus;
use orbit_types::workflow::{
    SHORTFALL_ACCEPTED_EVENT, SHORTFALL_DEFERRAL_ACTION_KIND, ShortfallAcceptedNote,
    UNMET_CRITERIA_HELD_EVENT, UNMET_CRITERIA_MET_BY_PIPELINE_EVENT, UNMET_CRITERIA_REPORTED_EVENT,
};

use super::landing::{
    LandingForge, MERGE_COMMIT, action_rows, live_cycle, mark_done, review_task, status,
};
use super::*;

/// The run whose implementer handed off the held criteria.
const REPORT_RUN: &str = "jrun-20261209-0000-aa";

/// A delivered `review` task tagged `tags`, held by completion on a report
/// naming `criteria` as `(index, "partial"|"unmet")`, and landed when
/// `landed` is set.
fn held_task(fx: &Fixture, criteria: &[(usize, &str)], tags: &[&str], landed: bool) -> String {
    let task = review_task(fx, &[]);
    fx.update_task(
        &task,
        TaskUpdateParams {
            tags: (!tags.is_empty()).then(|| tags.iter().map(ToString::to_string).collect()),
            execution_summary: Some("Delivered all but manual QA.".into()),
            ..Default::default()
        },
    );
    let report = json!({
        "run_id": REPORT_RUN,
        "criteria": criteria
            .iter()
            .map(|(criterion, shortfall)| json!({
                "criterion": criterion,
                "status": shortfall,
                "reason": "manual QA was not run",
            }))
            .collect::<Vec<_>>(),
    });
    fx.append_history(&task, UNMET_CRITERIA_REPORTED_EVENT, report.to_string());
    fx.append_history(
        &task,
        UNMET_CRITERIA_HELD_EVENT,
        format!("held for review; completion run {REPORT_RUN}"),
    );
    if landed {
        fx.append_history(
            &task,
            "landing_completed",
            json!({"delivery": {"merge_commit": MERGE_COMMIT, "base_ref": "main"}}).to_string(),
        );
    }
    task
}

fn accept(fx: &Fixture, run: &str, task: &str, acceptances: Value) -> Result<Value, String> {
    fx.as_cycle_agent(run, || {
        call(
            &fx.runtime,
            "orbit.task.update",
            json!({"id": task, "status": "done", "accept_shortfall": acceptances,
                   "model": "codex"}),
            McpCapability::Agent,
        )
    })
}

fn accepted_notes(fx: &Fixture, task: &str) -> Vec<ShortfallAcceptedNote> {
    task::get_task_history(fx.runtime.stored(), task)
        .unwrap()
        .iter()
        .filter(|entry| entry.event == SHORTFALL_ACCEPTED_EVENT)
        .map(|entry| serde_json::from_str(entry.note.as_deref().unwrap()).unwrap())
        .collect()
}

fn assert_refused(result: Result<Value, String>, condition: &str) {
    let error = result.expect_err(condition);
    assert!(error.contains("resident_right_refused"), "{error}");
    assert!(error.contains(condition), "{condition}: {error}");
}

#[test]
fn a_cycle_accepts_the_partial_criteria_of_a_landed_held_task_and_records_each() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::accept_shortfall::a_cycle_accepts_the_partial_criteria_of_a_landed_held_task_and_records_each",
    ) {
        return;
    }
    let mut fx = fixture();
    let forge = Arc::new(LandingForge::default());
    let (mandate, run) = live_cycle(&mut fx, &forge, &["accept_shortfall"]);
    let task = held_task(&fx, &[(1, "partial"), (2, "partial")], &[], true);
    let follow_up = fx.task("Run the manual QA the delivery skipped");

    // A missing reason for one held criterion is refused, naming it.
    assert_refused(
        accept(
            &fx,
            &run,
            &task,
            json!([{"criterion": 1, "reason": "QA moved to a follow-up",
                    "follow_up": follow_up}]),
        ),
        "held criterion 2 has no acceptance reason",
    );
    // `none` needs its own reason.
    assert_refused(
        accept(
            &fx,
            &run,
            &task,
            json!([
                {"criterion": 1, "reason": "QA moved to a follow-up", "follow_up": follow_up},
                {"criterion": 2, "reason": "The remaining host is retired", "follow_up": "none"},
            ]),
        ),
        "criterion 2 needs a non-empty `follow_up_reason`",
    );
    assert_eq!(status(&fx, &task), TaskStatus::Review);

    let acceptances = json!([
        {"criterion": 1, "reason": "QA moved to a follow-up", "follow_up": follow_up},
        {"criterion": 2, "reason": "The remaining host is retired", "follow_up": "none",
         "follow_up_reason": "Nothing is left to check once the host is gone"},
    ]);
    let done = accept(&fx, &run, &task, acceptances.clone()).unwrap();

    assert_eq!(done["status"], "done", "{done}");
    assert_eq!(status(&fx, &task), TaskStatus::Done);
    let key = done["resident_action_key"]
        .as_str()
        .expect("ledgered")
        .to_string();
    let rows = action_rows(&fx, &mandate, "orbit.task.update");
    assert_eq!(rows.last().map(|row| row.key.as_str()), Some(key.as_str()));
    let notes = accepted_notes(&fx, &task);
    assert_eq!(notes.len(), 1, "{notes:?}");
    let note = &notes[0];
    assert_eq!(note.action_key, key);
    assert_eq!(note.report_run_id, REPORT_RUN);
    assert_eq!(note.landed_commit, MERGE_COMMIT);
    assert_eq!(serde_json::to_value(&note.criteria).unwrap(), acceptances);
    let comments = task::get_task_comments(fx.runtime.stored(), &task).unwrap();
    let comment = &comments.last().expect("the acceptance comment").message;
    assert!(comment.contains(&key), "{comment}");
    assert!(
        comment.contains(&format!("follow-up {follow_up}")),
        "{comment}"
    );
    assert!(
        comment.contains("no follow-up: Nothing is left"),
        "{comment}"
    );
}

#[test]
fn accepting_a_shortfall_is_refused_until_the_delivery_lands() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::accept_shortfall::accepting_a_shortfall_is_refused_until_the_delivery_lands",
    ) {
        return;
    }
    let mut fx = fixture();
    let forge = Arc::new(LandingForge::default());
    let (_, run) = live_cycle(&mut fx, &forge, &["accept_shortfall"]);
    let task = held_task(&fx, &[(1, "partial")], &[], false);

    assert_refused(
        accept(
            &fx,
            &run,
            &task,
            json!([{"criterion": 1, "reason": "QA is optional here", "follow_up": "none",
                    "follow_up_reason": "Nothing to follow up"}]),
        ),
        "its latest delivery has not landed",
    );
    assert_eq!(status(&fx, &task), TaskStatus::Review);
    assert!(accepted_notes(&fx, &task).is_empty());
}

#[test]
fn accepting_a_shortfall_is_refused_for_an_excluded_tag_or_an_unmet_criterion() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::accept_shortfall::accepting_a_shortfall_is_refused_for_an_excluded_tag_or_an_unmet_criterion",
    ) {
        return;
    }
    let mut fx = fixture();
    let forge = Arc::new(LandingForge::default());
    let (_, run) = live_cycle(&mut fx, &forge, &["accept_shortfall"]);
    let acceptance = json!([{"criterion": 1, "reason": "QA is optional here",
                             "follow_up": "none", "follow_up_reason": "Nothing to follow up"}]);

    for tag in ["no-auto-approve", "breaking-change", "security", "design"] {
        let task = held_task(&fx, &[(1, "partial")], &[tag], true);
        assert_refused(
            accept(&fx, &run, &task, acceptance.clone()),
            &format!("it carries the `{tag}` tag"),
        );
        assert_eq!(status(&fx, &task), TaskStatus::Review, "{tag}");
    }

    // An unmet criterion stays with the operator, even beside a partial one.
    let task = held_task(&fx, &[(1, "partial"), (2, "unmet")], &[], true);
    assert_refused(
        accept(
            &fx,
            &run,
            &task,
            json!([
                {"criterion": 1, "reason": "QA is optional here", "follow_up": "none",
                 "follow_up_reason": "Nothing to follow up"},
                {"criterion": 2, "reason": "Not needed", "follow_up": "none",
                 "follow_up_reason": "Nothing to follow up"},
            ]),
        ),
        "criterion 2 is held unmet, not partial",
    );
    assert_eq!(status(&fx, &task), TaskStatus::Review);
}

#[test]
fn a_cycle_without_the_right_cannot_complete_a_held_task() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::accept_shortfall::a_cycle_without_the_right_cannot_complete_a_held_task",
    ) {
        return;
    }
    let mut fx = fixture();
    let forge = Arc::new(LandingForge::default());
    let (_, run) = live_cycle(&mut fx, &forge, &["merge"]);
    let task = held_task(&fx, &[(1, "partial")], &[], true);

    assert_refused(
        accept(
            &fx,
            &run,
            &task,
            json!([{"criterion": 1, "reason": "QA is optional here", "follow_up": "none",
                    "follow_up_reason": "Nothing to follow up"}]),
        ),
        "needs the `accept_shortfall` right",
    );
    // `merge` alone cannot waive the criteria by marking the task done.
    assert_refused(
        fx.as_cycle_agent(&run, || mark_done(&fx, &task)),
        "needs the `accept_shortfall` right",
    );
    assert_eq!(status(&fx, &task), TaskStatus::Review);

    // Outside a resident cycle the field is refused, not ignored.
    let error = call(
        &fx.runtime,
        "orbit.task.update",
        json!({"id": task, "status": "done", "accept_shortfall": [], "model": "codex"}),
        McpCapability::Agent,
    )
    .expect_err("only a resident cycle accepts a shortfall");
    assert!(error.contains("`accept_shortfall`"), "{error}");
    assert_eq!(status(&fx, &task), TaskStatus::Review);
}

#[test]
fn a_cycle_with_merge_completes_a_task_whose_criteria_the_pipeline_recorded_met() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::accept_shortfall::a_cycle_with_merge_completes_a_task_whose_criteria_the_pipeline_recorded_met",
    ) {
        return;
    }
    let mut fx = fixture();
    let forge = Arc::new(LandingForge::default());
    let (_, run) = live_cycle(&mut fx, &forge, &["merge"]);
    let task = held_task(&fx, &[(1, "partial"), (2, "partial")], &[], true);
    let met = |criterion: usize| {
        json!({"run_id": REPORT_RUN, "criteria": [{
            "criterion": criterion, "owed_to": "required_checks", "evidence": "checks passed",
        }]})
        .to_string()
    };

    // One criterion is still unrecorded: moving to done is refused.
    fx.append_history(&task, UNMET_CRITERIA_MET_BY_PIPELINE_EVENT, met(1));
    assert_refused(
        fx.as_cycle_agent(&run, || mark_done(&fx, &task)),
        "criterion 2 partial",
    );
    assert_eq!(status(&fx, &task), TaskStatus::Review);

    // Every reported criterion is recorded met: nothing is waived.
    fx.append_history(&task, UNMET_CRITERIA_MET_BY_PIPELINE_EVENT, met(2));
    fx.as_cycle_agent(&run, || mark_done(&fx, &task))
        .expect("nothing remains unmet");
    assert_eq!(status(&fx, &task), TaskStatus::Done);
}

#[test]
fn the_grant_recognises_accept_shortfall_and_still_refuses_an_unknown_right() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::accept_shortfall::the_grant_recognises_accept_shortfall_and_still_refuses_an_unknown_right",
    ) {
        return;
    }
    let fx = fixture();
    let watched = fx.task("Watched");
    let mandate = fx.mandate(&watched);
    let granted = fx.operator_call(
        "orbit.resident.grant",
        json!({"task_id": mandate, "add": ["accept_shortfall"],
               "workspaces": [fx.runtime.workspace_id().unwrap()]}),
    );
    assert!(
        granted.to_string().contains("\"accept_shortfall\""),
        "{granted}"
    );
    let error = call(
        &fx.runtime,
        "orbit.resident.grant",
        json!({"task_id": mandate, "add": ["waive_everything"]}),
        McpCapability::Operator,
    )
    .expect_err("an unknown right is refused");
    assert!(
        error.contains("unknown right `waive_everything`"),
        "{error}"
    );
    assert!(error.contains("accept_shortfall"), "{error}");
}

fn try_checkpoint(
    fx: &Fixture,
    brief: &Value,
    run: &str,
    actions: Vec<Value>,
) -> Result<Value, String> {
    let mandate = brief["task_id"].as_str().unwrap();
    let record = json!({
        "kind": "resident.checkpoint",
        "schema": 1,
        "mandate": mandate,
        "cycle": brief["cycle"],
        "run_id": run,
        "crew": "sol",
        "recovery_of": brief["recovery_of"],
        "wake": brief["wake"],
        "authority": {
            "rights": brief["authority"]["rights"],
            "observe_only": brief["authority"]["observe_only"],
            "narrowed_by": brief["authority"]["narrowed_by"],
        },
        "actions": actions,
        "decisions": [],
        "requests": [],
        "notes": "Deferred partial hold for review.",
        "next_wake": {"reason": "heartbeat", "not_before": Utc::now() + Duration::hours(2)},
        "continuity": "rebuilt",
        "outcome": "progress",
        "probe": false
    });
    resident::append_resident_checkpoint(
        fx.runtime.run(),
        mandate,
        record,
        Some("codex".into()),
        None,
    )
    .map_err(|error| error.to_string())
}

fn run_deferral_cycle(
    fx: &Fixture,
    mandate: &str,
    index: i64,
    extra_actions: Vec<(&str, &str, &str)>,
) -> Value {
    fx.update_task(
        mandate,
        TaskUpdateParams {
            comment: Some(format!("Operator wake {index}.")),
            ..Default::default()
        },
    );
    let run = fx.cycle_run(mandate, &format!("shortfall-defer-{index}"));
    let brief = fx.begin_cycle(&run, Utc::now() + Duration::hours(3 * index));
    let prefix = brief["action_key_prefix"].as_str().unwrap().to_string();
    let actions: Vec<Value> = extra_actions
        .into_iter()
        .enumerate()
        .map(|(position, (kind, subject, reference))| {
            json!({
                "key": format!("{prefix}{}", position + 1),
                "kind": kind,
                "subject": subject,
                "result": "ok",
                "ref": reference,
            })
        })
        .collect();
    try_checkpoint(fx, &brief, &run, actions).unwrap();
    fx.finish_cycle(&run);
    brief
}

fn task_warns(fx: &Fixture, task: &str) -> Vec<Value> {
    let listed = call(
        &fx.runtime,
        "orbit.notice.list",
        json!({"linked_task": task, "kind": "warn", "status": "all"}),
        McpCapability::Operator,
    )
    .unwrap();
    listed["notices"].as_array().unwrap().clone()
}

#[test]
fn a_cycle_holding_accept_shortfall_records_a_deferral_reason_when_leaving_an_eligible_hold() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::accept_shortfall::a_cycle_holding_accept_shortfall_records_a_deferral_reason_when_leaving_an_eligible_hold",
    ) {
        return;
    }
    let fx = fixture();
    let held = held_task(&fx, &[(1, "partial")], &[], true);
    let mandate = fx.mandate(&held);
    fx.grant(&mandate, &["accept_shortfall"]);

    let run = fx.cycle_run(&mandate, "deferral-required");
    let brief = fx.begin_cycle(&run, Utc::now());
    let holds = brief["shortfall_holds"].as_array().unwrap();
    assert_eq!(holds.len(), 1, "{brief}");
    assert_eq!(holds[0]["task_id"], held);
    assert_eq!(holds[0]["consecutive_deferrals"], 0);
    assert_eq!(holds[0]["warn_threshold"], 3);
    assert_eq!(holds[0]["warn_open"], false);

    // A checkpoint that neither settles the hold nor records a deferral is refused.
    let err = try_checkpoint(&fx, &brief, &run, vec![])
        .expect_err("leaving an eligible partial hold without a deferral must be refused");
    assert!(err.contains("resident_record_invalid"), "{err}");
    assert!(err.contains(&held), "{err}");

    // An empty deferral reason is also refused.
    let prefix = brief["action_key_prefix"].as_str().unwrap();
    let err = try_checkpoint(
        &fx,
        &brief,
        &run,
        vec![json!({
            "key": format!("{prefix}1"),
            "kind": SHORTFALL_DEFERRAL_ACTION_KIND,
            "subject": held,
            "result": "ok",
            "ref": "   ",
        })],
    )
    .expect_err("an empty deferral reason must be refused");
    assert!(err.contains("actions.ref"), "{err}");

    // Recording a non-empty deferral reason succeeds and is stored in the checkpoint.
    let reason = "Waiting for follow-up task ORB-999 before accepting criterion 1";
    let written = try_checkpoint(
        &fx,
        &brief,
        &run,
        vec![json!({
            "key": format!("{prefix}1"),
            "kind": SHORTFALL_DEFERRAL_ACTION_KIND,
            "subject": held,
            "result": "ok",
            "ref": reason,
        })],
    )
    .unwrap();
    assert_eq!(
        written["checkpoint"]["actions"][0]["kind"],
        SHORTFALL_DEFERRAL_ACTION_KIND
    );
    assert_eq!(written["checkpoint"]["actions"][0]["subject"], held);
    assert_eq!(written["checkpoint"]["actions"][0]["ref"], reason);
    fx.finish_cycle(&run);
    assert!(task_warns(&fx, &held).is_empty());

    // A mandate without `accept_shortfall` is unchanged: no deferral needed, no warn.
    let other_mandate = fx.mandate(&held);
    fx.grant(&other_mandate, &["merge"]);
    let other_run = fx.cycle_run(&other_mandate, "without-right");
    let other_brief = fx.begin_cycle(&other_run, Utc::now() + Duration::hours(1));
    assert_eq!(other_brief["shortfall_holds"], json!([]), "{other_brief}");
    try_checkpoint(&fx, &other_brief, &other_run, vec![]).unwrap();
    fx.finish_cycle(&other_run);
    assert!(task_warns(&fx, &held).is_empty());
}

#[test]
fn consecutive_shortfall_deferrals_post_one_warn_at_threshold_without_reposting() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::accept_shortfall::consecutive_shortfall_deferrals_post_one_warn_at_threshold_without_reposting",
    ) {
        return;
    }
    let fx = fixture();
    let held = held_task(&fx, &[(1, "partial")], &[], true);
    let mandate = fx.mandate(&held);
    fx.grant(&mandate, &["accept_shortfall"]);
    let reason = "Waiting on follow-up confirmation";

    // Cycles 1 and 2: below default threshold (3), no warn posted.
    let first = run_deferral_cycle(
        &fx,
        &mandate,
        1,
        vec![(SHORTFALL_DEFERRAL_ACTION_KIND, &held, reason)],
    );
    assert_eq!(first["shortfall_holds"][0]["consecutive_deferrals"], 0);
    assert!(task_warns(&fx, &held).is_empty());

    let second = run_deferral_cycle(
        &fx,
        &mandate,
        2,
        vec![(SHORTFALL_DEFERRAL_ACTION_KIND, &held, reason)],
    );
    assert_eq!(second["shortfall_holds"][0]["consecutive_deferrals"], 1);
    assert!(task_warns(&fx, &held).is_empty());

    // Cycle 3: reaches default threshold (3) -> exactly one warn posted on the task.
    let third = run_deferral_cycle(
        &fx,
        &mandate,
        3,
        vec![(SHORTFALL_DEFERRAL_ACTION_KIND, &held, reason)],
    );
    assert_eq!(third["shortfall_holds"][0]["consecutive_deferrals"], 2);
    let warns_after_3 = task_warns(&fx, &held);
    assert_eq!(warns_after_3.len(), 1, "{warns_after_3:?}");
    let warn = &warns_after_3[0];
    let warn_key = warn["dedupe_key"].as_str().unwrap().to_string();
    let warn_title = warn["title"].as_str().unwrap().to_string();
    let first_updated_at = warn["updated_at"].clone();
    assert_eq!(warn["status"], "open");
    assert_eq!(warn["linked_task"]["id"], held);
    assert_eq!(warn["reports"]["count"], 1);

    // Cycles 4 and 5: warn stays open in `open_warns` and is NOT re-posted.
    let fourth = run_deferral_cycle(
        &fx,
        &mandate,
        4,
        vec![
            (SHORTFALL_DEFERRAL_ACTION_KIND, &held, reason),
            ("warn", &warn_key, &warn_title),
        ],
    );
    assert_eq!(fourth["shortfall_holds"][0]["consecutive_deferrals"], 3);
    assert_eq!(fourth["shortfall_holds"][0]["warn_open"], true);
    assert_eq!(fourth["open_warns"].as_array().unwrap().len(), 1);
    let warns_after_4 = task_warns(&fx, &held);
    assert_eq!(warns_after_4.len(), 1);
    assert_eq!(warns_after_4[0]["updated_at"], first_updated_at);
    assert_eq!(warns_after_4[0]["reports"]["count"], 1);

    let fifth = run_deferral_cycle(
        &fx,
        &mandate,
        5,
        vec![
            (SHORTFALL_DEFERRAL_ACTION_KIND, &held, reason),
            ("warn", &warn_key, &warn_title),
        ],
    );
    assert_eq!(fifth["shortfall_holds"][0]["consecutive_deferrals"], 4);
    let warns_after_5 = task_warns(&fx, &held);
    assert_eq!(warns_after_5.len(), 1);
    assert_eq!(warns_after_5[0]["updated_at"], first_updated_at);
    assert_eq!(warns_after_5[0]["reports"]["count"], 1);

    // Cycle 6 carries the 3rd restatement of the warn; Cycle 7's `standing_warns`
    // sees it as `escalate` (ORB-34181 integration).
    run_deferral_cycle(
        &fx,
        &mandate,
        6,
        vec![
            (SHORTFALL_DEFERRAL_ACTION_KIND, &held, reason),
            ("warn", &warn_key, &warn_title),
        ],
    );
    let seventh = run_deferral_cycle(
        &fx,
        &mandate,
        7,
        vec![
            (SHORTFALL_DEFERRAL_ACTION_KIND, &held, reason),
            ("warn", &warn_key, &warn_title),
        ],
    );
    assert_eq!(seventh["standing_warns"][0]["subject"], warn_key);
    assert_eq!(
        seventh["standing_warns"][0]["state"], "escalate",
        "{seventh}"
    );
}

#[test]
fn configured_shortfall_deferral_threshold_controls_when_warn_is_posted() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::accept_shortfall::configured_shortfall_deferral_threshold_controls_when_warn_is_posted",
    ) {
        return;
    }
    let mut fx = fixture();
    std::fs::write(
        fx.repo.join(".orbit/config.toml"),
        format!("{CONFIG}\n[resident]\nshortfall_deferral_warn_cycles = 2\n"),
    )
    .unwrap();
    fx.runtime = orbit_core::composition::from_roots(&fx.global, &fx.repo.join(".orbit")).unwrap();
    fx.jobs = orbit_core::runtime::JobRuns::shared(
        fx.runtime.sqlite_store().unwrap(),
        fx.runtime.workspace_id().unwrap(),
    );

    let held = held_task(&fx, &[(1, "partial")], &[], true);
    let mandate = fx.mandate(&held);
    fx.grant(&mandate, &["accept_shortfall"]);
    let reason = "Deferred under custom threshold";

    let first = run_deferral_cycle(
        &fx,
        &mandate,
        1,
        vec![(SHORTFALL_DEFERRAL_ACTION_KIND, &held, reason)],
    );
    assert_eq!(first["shortfall_holds"][0]["warn_threshold"], 2);
    assert!(task_warns(&fx, &held).is_empty());

    let second = run_deferral_cycle(
        &fx,
        &mandate,
        2,
        vec![(SHORTFALL_DEFERRAL_ACTION_KIND, &held, reason)],
    );
    assert_eq!(second["shortfall_holds"][0]["consecutive_deferrals"], 1);
    let warns = task_warns(&fx, &held);
    assert_eq!(warns.len(), 1, "{warns:?}");

    // Cycle 3 does not re-post.
    run_deferral_cycle(
        &fx,
        &mandate,
        3,
        vec![(SHORTFALL_DEFERRAL_ACTION_KIND, &held, reason)],
    );
    let warns_after_3 = task_warns(&fx, &held);
    assert_eq!(warns_after_3.len(), 1);
    assert_eq!(warns_after_3[0]["reports"]["count"], 1);
}
