//! ORB-34181: a warn or blocked reason a resident restated for three
//! consecutive checkpoints with no change was repeated all night while nobody
//! acted. The brief now names it for escalation once, records the escalation
//! so it is not repeated, and leaves a warn about a pull request that already
//! has an open landing-stop request to that request.

use orbit_core::app::task::{self, AgentDecisionRaise, LANDING_STOP_DECISION_TAG, TaskAddParams};
use orbit_core::runtime::context::ActorIdentity;
use orbit_types::task::AgentDecisionOptionInput;

use super::*;

const ASK: &str = "Merge #13627";

/// A mandate with an empty watch list.
fn mandate(fx: &Fixture) -> String {
    let id = fx.add_task(TaskAddParams {
        title: "[orchestration]: keep the workspace healthy - sol".into(),
        tags: vec!["resident".into()],
        ..Default::default()
    });
    fx.update_task(
        &id,
        TaskUpdateParams {
            upsert_artifacts: vec![TaskArtifact::from_text(
                "resident/mandate.json",
                json!({
                    "schema": "resident.mandate/v1",
                    "goal": "Keep the workspace's delivery moving",
                    "exit_criteria": ["The operator ends the mandate"],
                    "workspaces": [fx.runtime.base().workspace_id().unwrap()],
                    "crew": "sol",
                    "cadence": {"floor_minutes": 5, "heartbeat_minutes": 20}
                })
                .to_string(),
            )],
            ..Default::default()
        },
    );
    id
}

/// One cycle number `index`: `act` runs as the cycle's agent, then the
/// checkpoint carries `entries` as `(kind, subject, ref)` actions. Returns the
/// brief's `standing_warns`.
fn cycle_with(
    fx: &Fixture,
    mandate: &str,
    index: i64,
    entries: &[(&str, &str, &str)],
    act: impl FnOnce(),
) -> Value {
    cycle_recording(fx, mandate, index, entries, json!({}), act)
}

/// As [`cycle_with`], the checkpoint also carrying `overrides` (an outcome).
/// An `action_result` override sets every action's result instead of `ok`.
fn cycle_recording(
    fx: &Fixture,
    mandate: &str,
    index: i64,
    entries: &[(&str, &str, &str)],
    overrides: Value,
    act: impl FnOnce(),
) -> Value {
    cycle_brief(fx, mandate, index, entries, overrides, act)["standing_warns"].clone()
}

/// As [`cycle_recording`], returning the whole brief.
fn cycle_brief(
    fx: &Fixture,
    mandate: &str,
    index: i64,
    entries: &[(&str, &str, &str)],
    overrides: Value,
    act: impl FnOnce(),
) -> Value {
    cycle_brief_by(fx, None, mandate, index, entries, overrides, act)
}

/// As [`cycle_brief`]; `operator` writes the checkpoint under its own label
/// instead of Codex attribution.
fn cycle_brief_by(
    fx: &Fixture,
    operator: Option<&Run>,
    mandate: &str,
    index: i64,
    entries: &[(&str, &str, &str)],
    overrides: Value,
    act: impl FnOnce(),
) -> Value {
    // A heartbeat alone is skipped by core; an operator comment is a wake.
    fx.update_task(
        mandate,
        TaskUpdateParams {
            comment: Some(format!("Operator note {index}.")),
            ..Default::default()
        },
    );
    let run = fx.cycle_run(mandate, &format!("standing-warn-{index}"));
    let brief = fx.begin_cycle(&run, Utc::now() + Duration::hours(3 * index));
    fx.as_cycle_agent(&run, act);
    assert_eq!(brief["cycle_count"], 1, "{brief}");
    let prefix = brief["action_key_prefix"].as_str().unwrap().to_string();
    let mut overrides = overrides;
    let result = overrides
        .as_object_mut()
        .unwrap()
        .remove("action_result")
        .map_or("ok".to_string(), |value| {
            value.as_str().unwrap().to_string()
        });
    let actions: Vec<Value> = entries
        .iter()
        .enumerate()
        .map(|(position, (kind, subject, reference))| {
            json!({"key": format!("{prefix}{}", position + 1), "kind": kind,
                   "subject": subject, "result": result, "ref": reference})
        })
        .collect();
    let mut record = json!({"actions": actions, "outcome": "progress"});
    record
        .as_object_mut()
        .unwrap()
        .extend(overrides.as_object().unwrap().clone());
    match operator {
        Some(runtime) => {
            fx.write_checkpoint_as(runtime, None, &brief, &run, record);
        }
        None => {
            fx.write_checkpoint(&brief, &run, record);
        }
    }
    fx.finish_cycle(&run);
    brief
}

fn cycle(fx: &Fixture, mandate: &str, index: i64, entries: &[(&str, &str, &str)]) -> Value {
    cycle_with(fx, mandate, index, entries, || {})
}

fn only(standing: &Value) -> &Value {
    let list = standing.as_array().unwrap();
    assert_eq!(list.len(), 1, "{standing}");
    &list[0]
}

fn warn_key(mandate: &str) -> String {
    format!(
        "{}warn:pr-13627",
        orbit_types::record::resident_notice_key_prefix(mandate)
    )
}

#[test]
fn a_warn_restated_for_three_checkpoints_escalates_once() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::standing_warn::a_warn_restated_for_three_checkpoints_escalates_once",
    ) {
        return;
    }
    let fx = fixture();
    let mandate = mandate(&fx);
    let key = warn_key(&mandate);
    let warn = ("warn", key.as_str(), ASK);

    assert_eq!(cycle(&fx, &mandate, 1, &[warn]), json!([]));
    let second = cycle(&fx, &mandate, 2, &[warn]);
    assert_eq!(only(&second)["state"], "restated");
    assert_eq!(only(&second)["restated_checkpoints"], 1);
    let third = cycle(&fx, &mandate, 3, &[warn]);
    assert_eq!(only(&third)["state"], "restated");
    assert_eq!(only(&third)["restated_checkpoints"], 2);

    // Three checkpoints in a row carry it: this cycle escalates, and records it.
    let fourth = cycle(
        &fx,
        &mandate,
        4,
        &[warn, ("warn-escalation", key.as_str(), "DR-example")],
    );
    assert_eq!(only(&fourth)["state"], "escalate", "{fourth}");
    assert_eq!(only(&fourth)["restated_checkpoints"], 3);

    // The escalation is recorded: later cycles are told not to repeat it.
    for index in 5..=6 {
        let later = cycle(&fx, &mandate, index, &[warn]);
        assert_eq!(only(&later)["state"], "escalated", "{later}");
    }

    // A reworded ask is a new ask and counts from one again.
    let reworded = ("warn", key.as_str(), "Merge #13627 after the rerun");
    cycle(&fx, &mandate, 7, &[reworded]);
    let after = cycle(&fx, &mandate, 8, &[reworded]);
    assert_eq!(only(&after)["state"], "restated", "{after}");
    assert_eq!(only(&after)["restated_checkpoints"], 1);
}

/// A cycle that begins and dies before it writes a checkpoint; the next
/// cycle's begin synthesizes its `incomplete` checkpoint.
fn crashed_cycle(fx: &Fixture, mandate: &str, index: i64) {
    fx.update_task(
        mandate,
        TaskUpdateParams {
            comment: Some(format!("Operator note {index}.")),
            ..Default::default()
        },
    );
    let run = fx.cycle_run(mandate, &format!("standing-warn-{index}"));
    fx.begin_cycle(&run, Utc::now() + Duration::hours(3 * index));
    fx.stop_run(&run, JobRunState::Failed);
}

#[test]
fn an_escalation_recorded_without_the_warn_is_still_escalated_later() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::standing_warn::an_escalation_recorded_without_the_warn_is_still_escalated_later",
    ) {
        return;
    }
    let fx = fixture();
    let mandate = mandate(&fx);
    let key = warn_key(&mandate);
    let warn = ("warn", key.as_str(), ASK);

    for index in 1..=3 {
        cycle(&fx, &mandate, index, &[warn]);
    }
    // The escalation cycle records only `warn-escalation` (the incident
    // fallback re-posts under another key instead of repeating the warn).
    let fourth = cycle(
        &fx,
        &mandate,
        4,
        &[(
            "warn-escalation",
            key.as_str(),
            "resident:escalated:pr-13627",
        )],
    );
    assert_eq!(only(&fourth)["state"], "escalate", "{fourth}");

    // Three more checkpoints restate the unchanged ask: still escalated.
    assert_eq!(cycle(&fx, &mandate, 5, &[warn]), json!([]));
    for index in 6..=8 {
        let later = cycle(&fx, &mandate, index, &[warn]);
        assert_eq!(only(&later)["state"], "escalated", "{later}");
    }

    // A reworded ask is a new ask and counts from one again.
    let reworded = ("warn", key.as_str(), "Merge #13627 after the rerun");
    cycle(&fx, &mandate, 9, &[reworded]);
    let after = cycle(&fx, &mandate, 10, &[reworded]);
    assert_eq!(only(&after)["state"], "restated", "{after}");
    assert_eq!(only(&after)["restated_checkpoints"], 1);
}

#[test]
fn an_escalation_only_checkpoint_does_not_escalate_a_reworded_ask() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::standing_warn::an_escalation_only_checkpoint_does_not_escalate_a_reworded_ask",
    ) {
        return;
    }
    let fx = fixture();
    let mandate = mandate(&fx);
    let key = warn_key(&mandate);
    let warn = ("warn", key.as_str(), ASK);
    let reworded = ("warn", key.as_str(), "Merge #13627 after the rerun");

    for index in 1..=3 {
        cycle(&fx, &mandate, index, &[warn]);
    }
    cycle(
        &fx,
        &mandate,
        4,
        &[("warn-escalation", key.as_str(), "DR-example")],
    );
    cycle(&fx, &mandate, 5, &[reworded]);
    let sixth = cycle(&fx, &mandate, 6, &[reworded]);
    assert_eq!(only(&sixth)["state"], "restated", "{sixth}");
    assert_eq!(only(&sixth)["restated_checkpoints"], 1);
    cycle(&fx, &mandate, 7, &[reworded]);
    let eighth = cycle(&fx, &mandate, 8, &[reworded]);
    assert_eq!(only(&eighth)["state"], "escalate", "{eighth}");
}

#[test]
fn an_incomplete_checkpoint_after_escalation_keeps_the_ask_escalated() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::standing_warn::an_incomplete_checkpoint_after_escalation_keeps_the_ask_escalated",
    ) {
        return;
    }
    let fx = fixture();
    let mandate = mandate(&fx);
    let key = warn_key(&mandate);
    let warn = ("warn", key.as_str(), ASK);

    for index in 1..=3 {
        cycle(&fx, &mandate, index, &[warn]);
    }
    cycle(
        &fx,
        &mandate,
        4,
        &[warn, ("warn-escalation", key.as_str(), "DR-example")],
    );
    crashed_cycle(&fx, &mandate, 5);

    // The recovery cycle sees the synthesized `incomplete` checkpoint, and
    // it neither drops the escalation nor ends the streak.
    for index in 6..=9 {
        let later = cycle(&fx, &mandate, index, &[warn]);
        assert_eq!(only(&later)["state"], "escalated", "{later}");
    }

    // A reworded ask is a new ask and counts from one again.
    let reworded = ("warn", key.as_str(), "Merge #13627 after the rerun");
    cycle(&fx, &mandate, 10, &[reworded]);
    let after = cycle(&fx, &mandate, 11, &[reworded]);
    assert_eq!(only(&after)["state"], "restated", "{after}");
    assert_eq!(only(&after)["restated_checkpoints"], 1);
}

#[test]
fn an_incomplete_checkpoint_the_agent_wrote_keeps_its_escalation() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::standing_warn::an_incomplete_checkpoint_the_agent_wrote_keeps_its_escalation",
    ) {
        return;
    }
    let fx = fixture();
    let mandate = mandate(&fx);
    let key = warn_key(&mandate);
    let warn = ("warn", key.as_str(), ASK);

    for index in 1..=3 {
        cycle(&fx, &mandate, index, &[warn]);
    }
    // The agent escalates, then records work it left unfinished. Unlike a
    // synthesized checkpoint, this one is an accepted observation.
    let fourth = cycle_recording(
        &fx,
        &mandate,
        4,
        &[warn, ("warn-escalation", key.as_str(), "DR-example")],
        json!({"outcome": "incomplete", "error": "ran out of time before the rerun"}),
        || {},
    );
    assert_eq!(only(&fourth)["state"], "escalate", "{fourth}");

    // The escalation survives it, so no second one is asked for.
    let fifth = cycle(&fx, &mandate, 5, &[warn]);
    assert_eq!(only(&fifth)["state"], "escalated", "{fifth}");
    assert_eq!(only(&fifth)["restated_checkpoints"], 4);

    // An agent-written incomplete checkpoint that does not restate the ask
    // ends the streak, as any other observation does; a crash does not.
    cycle_recording(
        &fx,
        &mandate,
        6,
        &[],
        json!({"outcome": "incomplete", "error": "stopped early"}),
        || {},
    );
    assert_eq!(cycle(&fx, &mandate, 7, &[warn]), json!([]));
}

#[test]
fn an_operator_checkpoint_labelled_like_a_synthesized_one_keeps_its_escalation() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::standing_warn::an_operator_checkpoint_labelled_like_a_synthesized_one_keeps_its_escalation",
    ) {
        return;
    }
    let fx = fixture();
    let mandate = mandate(&fx);
    let key = warn_key(&mandate);
    let warn = ("warn", key.as_str(), ASK);
    // `system` is a label a local operator may write under; the comment then
    // reads as the author core's own synthesized records carry.
    let operator = orbit_core::runtime::with_actor(
        orbit_core::composition::from_roots(&fx.global, &fx.repo.join(".orbit")).unwrap(),
        ActorIdentity::human("system"),
    );

    for index in 1..=3 {
        cycle(&fx, &mandate, index, &[warn]);
    }
    let fourth = cycle_brief_by(
        &fx,
        Some(&operator),
        &mandate,
        4,
        &[warn, ("warn-escalation", key.as_str(), "DR-example")],
        json!({"outcome": "incomplete", "error": "ran out of time before the rerun"}),
        || {},
    );
    assert_eq!(
        only(&fourth["standing_warns"])["state"],
        "escalate",
        "{fourth}"
    );
    let comments = task::get_task_comments(fx.runtime.stored(), &mandate).unwrap();
    assert!(
        comments.iter().any(|comment| comment.by == "system"
            && comment.message.contains("ran out of time before the rerun")),
        "the operator's checkpoint must carry the synthesized author label: {comments:?}"
    );

    // The accepted escalation is observed, so it is not asked for again.
    let fifth = cycle(&fx, &mandate, 5, &[warn]);
    assert_eq!(only(&fifth)["state"], "escalated", "{fifth}");
    assert_eq!(only(&fifth)["restated_checkpoints"], 4);
}

#[test]
fn an_escalation_that_failed_or_was_refused_leaves_the_ask_to_escalate() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::standing_warn::an_escalation_that_failed_or_was_refused_leaves_the_ask_to_escalate",
    ) {
        return;
    }
    let fx = fixture();
    let mandate = mandate(&fx);
    let key = warn_key(&mandate);
    let warn = ("warn", key.as_str(), ASK);
    let escalation = ("warn-escalation", key.as_str(), "DR-example");

    for index in 1..=3 {
        cycle(&fx, &mandate, index, &[warn]);
    }
    // An accepted incomplete checkpoint restates the warn, and its escalation
    // failed: the next brief still asks for the escalation.
    let mut index = 4;
    for result in ["failed", "refused"] {
        let unsuccessful = cycle_recording(
            &fx,
            &mandate,
            index,
            &[warn, escalation],
            json!({"outcome": "incomplete", "error": "escalation did not land",
                   "action_result": result}),
            || {},
        );
        assert_eq!(
            only(&unsuccessful)["state"],
            "escalate",
            "{result}: {unsuccessful}"
        );
        index += 1;
    }
    // An escalation-only attempt that failed is transparent: it neither
    // counts nor ends the streak, and the ask is still to escalate.
    cycle_recording(
        &fx,
        &mandate,
        index,
        &[escalation],
        json!({"action_result": "failed"}),
        || {},
    );
    assert_eq!(cycle(&fx, &mandate, index + 1, &[warn]), json!([]));
    let after = cycle(&fx, &mandate, index + 2, &[warn, escalation]);
    assert_eq!(only(&after)["state"], "escalate", "{after}");
    assert_eq!(only(&after)["restated_checkpoints"], 6, "{after}");

    // The retry succeeded: the ask is escalated from then on.
    let later = cycle(&fx, &mandate, index + 3, &[warn]);
    assert_eq!(only(&later)["state"], "escalated", "{later}");
}

#[test]
fn an_already_done_escalation_in_an_incomplete_checkpoint_deduplicates() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::standing_warn::an_already_done_escalation_in_an_incomplete_checkpoint_deduplicates",
    ) {
        return;
    }
    let fx = fixture();
    let mandate = mandate(&fx);
    let key = warn_key(&mandate);
    let warn = ("warn", key.as_str(), ASK);

    for index in 1..=3 {
        cycle(&fx, &mandate, index, &[warn]);
    }
    let fourth = cycle_recording(
        &fx,
        &mandate,
        4,
        &[warn, ("warn-escalation", key.as_str(), "DR-example")],
        json!({"outcome": "incomplete", "error": "stopped early",
               "action_result": "already_done"}),
        || {},
    );
    assert_eq!(only(&fourth)["state"], "escalate", "{fourth}");
    let fifth = cycle(&fx, &mandate, 5, &[warn]);
    assert_eq!(only(&fifth)["state"], "escalated", "{fifth}");
}

#[test]
fn a_blocked_reason_counts_and_a_gap_resets_the_count() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::standing_warn::a_blocked_reason_counts_and_a_gap_resets_the_count",
    ) {
        return;
    }
    let fx = fixture();
    let mandate = mandate(&fx);
    let blocked = ("blocked", "ORB-33994", "still blocked on umbrella regen");

    cycle(&fx, &mandate, 1, &[blocked]);
    cycle(&fx, &mandate, 2, &[blocked]);
    cycle(&fx, &mandate, 3, &[blocked]);
    let fourth = cycle(&fx, &mandate, 4, &[]);
    assert_eq!(only(&fourth)["kind"], "blocked", "{fourth}");
    assert_eq!(only(&fourth)["state"], "escalate", "{fourth}");

    // The cycle that carried nothing ended the run: it is not standing now.
    assert_eq!(cycle(&fx, &mandate, 5, &[blocked]), json!([]));
    let again = cycle(&fx, &mandate, 6, &[blocked]);
    assert_eq!(only(&again)["restated_checkpoints"], 1, "{again}");
}

/// Core's landing stop holder for pull request #13627, with its open request.
/// Returns `(holder, request)`.
fn landing_stop(fx: &Fixture) -> (String, String) {
    landing_stop_for_pull(fx, 13627)
}

/// Core's landing stop holder for `number`, with its open request.
/// Returns `(holder, request)`.
fn landing_stop_for_pull(fx: &Fixture, number: u64) -> (String, String) {
    let holder = fx.add_task(TaskAddParams {
        title: format!("Landing stop: pull request #{number}"),
        description: format!(
            "Required checks failed.\n\nStop identity: ORB-34000 #{number} c9f97721"
        ),
        tags: vec![LANDING_STOP_DECISION_TAG.into()],
        crew: Some("dk".into()),
        ..Default::default()
    });
    let request = task::raise_agent_decision_request(
        &fx.runtime,
        AgentDecisionRaise {
            task_id: holder.clone(),
            question: format!("Pull request #{number} failed its checks. What now?"),
            options: vec![
                AgentDecisionOptionInput {
                    label: "Discard".into(),
                    consequence: "Run the task again.".into(),
                    risk_tier: None,
                    recommended: true,
                    acts: Vec::new(),
                },
                AgentDecisionOptionInput {
                    label: "Leave it".into(),
                    consequence: "Nothing changes.".into(),
                    risk_tier: None,
                    recommended: false,
                    acts: Vec::new(),
                },
            ],
            topic: None,
            filer: "owner-landing".into(),
        },
    )
    .unwrap()
    .request
    .id;
    (holder, request)
}

/// Gives the workspace the GitHub remote `org/repo`, the repository its own
/// pull requests belong to.
fn set_origin(fx: &Fixture) {
    set_origin_url(fx, "https://github.com/org/repo.git");
}

/// Gives the workspace `url` as its `origin` remote.
fn set_origin_url(fx: &Fixture, url: &str) {
    let status = crate::git_test_support::command()
        .args(["remote", "add", "origin", url])
        .current_dir(&fx.repo)
        .status()
        .unwrap();
    assert!(status.success(), "git remote add");
}

/// Posts each `(key, evidence)` warn as the cycle's agent, restates all of
/// them on three more checkpoints, optionally closes them, and returns the
/// fourth brief's `standing_warns`. A null `evidence` posts none.
fn restate_four_times(
    fx: &Fixture,
    mandate: &str,
    warns: &[(String, Value)],
    close: bool,
) -> Value {
    let entries: Vec<(&str, &str, &str)> = warns
        .iter()
        .map(|(key, _)| ("warn", key.as_str(), ASK))
        .collect();
    let post = || {
        for (key, evidence) in warns {
            let mut input = json!({"kind": "warn", "title": ASK, "dedupe_key": key});
            if !evidence.is_null() {
                input["evidence"] = json!([{"type": "pull_request", "value": evidence}]);
            }
            fx.agent_call("orbit.notice.post", input).unwrap();
        }
    };
    cycle_with(fx, mandate, 1, &entries, post);
    if close {
        for (key, _) in warns {
            fx.operator_call(
                "orbit.notice.close",
                json!({"dedupe_key": key, "reason": "cleared"}),
            );
        }
    }
    cycle(fx, mandate, 2, &entries);
    cycle(fx, mandate, 3, &entries);
    cycle(fx, mandate, 4, &entries)
}

#[test]
fn a_warn_about_a_pull_request_with_a_landing_stop_request_is_covered_by_it() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::standing_warn::a_warn_about_a_pull_request_with_a_landing_stop_request_is_covered_by_it",
    ) {
        return;
    }
    let fx = fixture();
    let mandate = mandate(&fx);
    let (holder, request) = landing_stop(&fx);
    set_origin(&fx);
    let prefix = orbit_types::record::resident_notice_key_prefix(&mandate);

    // Every way to name pull request #13627 as evidence. A sub-page or a
    // fragment (a comment id) never changes which pull request it is.
    let pull = "https://github.com/org/repo/pull/13627";
    let warns: Vec<(String, Value)> = [
        "#13627".to_string(),
        "org/repo#13627".to_string(),
        pull.to_string(),
        format!("{pull}/checks"),
        format!("{pull}/files"),
        format!("{pull}#issuecomment-99999"),
    ]
    .into_iter()
    .enumerate()
    .map(|(index, value)| (format!("{prefix}warn:evidence-{index}"), json!(value)))
    .collect();

    // Restated enough to escalate, but the request already asks: cite it.
    let fourth = restate_four_times(&fx, &mandate, &warns, false);
    let list = fourth.as_array().unwrap();
    assert_eq!(list.len(), warns.len(), "{fourth}");
    for entry in list {
        assert_eq!(entry["state"], "covered", "{entry}");
        assert_eq!(entry["detail"]["landing_stop_request"], request.as_str());
        assert_eq!(entry["detail"]["holder"], holder.as_str());
    }
}

#[test]
fn a_suffix_pull_number_does_not_cover_a_warn_for_a_different_path_pull() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::standing_warn::a_suffix_pull_number_does_not_cover_a_warn_for_a_different_path_pull",
    ) {
        return;
    }
    let fx = fixture();
    let mandate = mandate(&fx);
    let (_holder, _request) = landing_stop_for_pull(&fx, 99999);
    set_origin(&fx);
    let prefix = orbit_types::record::resident_notice_key_prefix(&mandate);

    // A query or fragment can mention a different PR, but only the URL path
    // identifies the pull request the warn is about.
    let warns: Vec<(String, Value)> = [
        "https://github.com/org/repo/pull/13627?next=/pull/99999/checks".to_string(),
        "https://github.com/org/repo/pull/13627#/pull/99999/checks".to_string(),
    ]
    .into_iter()
    .enumerate()
    .map(|(index, value)| (format!("{prefix}warn:suffix-{index}"), json!(value)))
    .collect();

    let fourth = restate_four_times(&fx, &mandate, &warns, false);
    let list = fourth.as_array().unwrap();
    assert_eq!(list.len(), warns.len(), "{fourth}");
    for entry in list {
        assert_eq!(entry["state"], "escalate", "{entry}");
        assert!(entry["detail"].is_null(), "{entry}");
    }
}

#[test]
fn a_warn_in_the_documented_shape_with_no_evidence_is_covered_by_the_request() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::standing_warn::a_warn_in_the_documented_shape_with_no_evidence_is_covered_by_the_request",
    ) {
        return;
    }
    let fx = fixture();
    let mandate = mandate(&fx);
    let (holder, request) = landing_stop(&fx);

    // The reference's shape: a `warn:pr-<number>` key, a title, no evidence.
    let warns = [(warn_key(&mandate), Value::Null)];
    let fourth = restate_four_times(&fx, &mandate, &warns, false);
    let entry = only(&fourth);
    assert_eq!(entry["state"], "covered", "{fourth}");
    assert_eq!(entry["detail"]["landing_stop_request"], request.as_str());
    assert_eq!(entry["detail"]["holder"], holder.as_str());
}

#[test]
fn a_closed_warn_is_not_covered_by_a_landing_stop_request() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::standing_warn::a_closed_warn_is_not_covered_by_a_landing_stop_request",
    ) {
        return;
    }
    let fx = fixture();
    let mandate = mandate(&fx);
    landing_stop(&fx);

    let warns = [(warn_key(&mandate), Value::Null)];
    let fourth = restate_four_times(&fx, &mandate, &warns, true);
    assert_eq!(only(&fourth)["state"], "escalate", "{fourth}");
}

#[test]
fn a_warn_naming_another_repository_is_not_covered_by_a_local_request_with_its_number() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::standing_warn::a_warn_naming_another_repository_is_not_covered_by_a_local_request_with_its_number",
    ) {
        return;
    }
    let fx = fixture();
    let mandate = mandate(&fx);
    let (holder, request) = landing_stop(&fx);
    set_origin(&fx);
    let prefix = orbit_types::record::resident_notice_key_prefix(&mandate);

    // Pull request #13627 of `org/repo` has the open request. The same number
    // in another repository, however it is written, is a different pull
    // request; the evidence wins over the `pr-13627` key of the last warn.
    let foreign = "https://github.com/foreign/other/pull/13627";
    let mut warns: Vec<(String, Value)> = [
        "foreign/other#13627".to_string(),
        foreign.to_string(),
        format!("{foreign}/checks"),
        format!("{foreign}#issuecomment-99999"),
        "https://gitlab.com/org/repo/pull/13627".to_string(),
    ]
    .into_iter()
    .enumerate()
    .map(|(index, value)| (format!("{prefix}warn:foreign-{index}"), json!(value)))
    .collect();
    warns.push((warn_key(&mandate), json!("foreign/other#13627")));
    // The same pull request as the local one, qualified in any case, and the
    // unqualified `#13627`, stay covered.
    let local: Vec<(String, Value)> = ["ORG/Repo#13627", "#13627", "13627"]
        .into_iter()
        .enumerate()
        .map(|(index, value)| (format!("{prefix}warn:local-{index}"), json!(value)))
        .collect();
    warns.extend(local.clone());

    let fourth = restate_four_times(&fx, &mandate, &warns, false);
    let list = fourth.as_array().unwrap();
    assert_eq!(list.len(), warns.len(), "{fourth}");
    for entry in list {
        let subject = entry["subject"].as_str().unwrap();
        if local.iter().any(|(key, _)| key == subject) {
            assert_eq!(entry["state"], "covered", "{entry}");
            assert_eq!(entry["detail"]["landing_stop_request"], request.as_str());
            assert_eq!(entry["detail"]["holder"], holder.as_str());
        } else {
            assert_eq!(entry["state"], "escalate", "{entry}");
            assert!(entry["detail"].is_null(), "{entry}");
        }
    }
}

#[test]
fn an_ssh_url_origin_still_covers_qualified_local_evidence_and_not_foreign() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::standing_warn::an_ssh_url_origin_still_covers_qualified_local_evidence_and_not_foreign",
    ) {
        return;
    }
    let fx = fixture();
    let mandate = mandate(&fx);
    let (holder, request) = landing_stop(&fx);
    set_origin_url(&fx, "ssh://git@github.com/org/repo.git");
    let prefix = orbit_types::record::resident_notice_key_prefix(&mandate);

    let local = [
        "org/repo#13627",
        "ORG/Repo#13627",
        "https://github.com/org/repo/pull/13627",
    ];
    let foreign = [
        "foreign/other#13627",
        "https://github.com/foreign/other/pull/13627",
    ];
    let warns: Vec<(String, Value)> = local
        .iter()
        .map(|value| ("local", value))
        .chain(foreign.iter().map(|value| ("foreign", value)))
        .enumerate()
        .map(|(index, (label, value))| (format!("{prefix}warn:{label}-{index}"), json!(value)))
        .collect();

    let fourth = restate_four_times(&fx, &mandate, &warns, false);
    let list = fourth.as_array().unwrap();
    assert_eq!(list.len(), warns.len(), "{fourth}");
    for entry in list {
        let subject = entry["subject"].as_str().unwrap();
        if subject.contains("warn:local-") {
            assert_eq!(entry["state"], "covered", "{entry}");
            assert_eq!(entry["detail"]["landing_stop_request"], request.as_str());
            assert_eq!(entry["detail"]["holder"], holder.as_str());
        } else {
            assert_eq!(entry["state"], "escalate", "{entry}");
            assert!(entry["detail"].is_null(), "{entry}");
        }
    }
}

/// More retained warns than one notice listing returns, all newer than the
/// mandate's own warn, in a workspace the mandate does not cover: `closed`
/// ones ended, the rest still open (the per-workspace open cap is 20).
fn unrelated_warns(fx: &Fixture, count: usize) {
    let repo = fx.repo.parent().unwrap().join("unrelated");
    std::fs::create_dir_all(repo.join(".orbit")).unwrap();
    std::fs::write(repo.join(".orbit/config.toml"), CONFIG).unwrap();
    let other = orbit_core::composition::from_roots(&fx.global, &repo.join(".orbit")).unwrap();
    assert_ne!(
        other.base().workspace_id().unwrap(),
        fx.runtime.base().workspace_id().unwrap()
    );
    for index in 0..count {
        let key = format!("unrelated:warn-{index}");
        call(
            &other,
            "orbit.notice.post",
            json!({"kind": "warn", "title": "Unrelated", "dedupe_key": key}),
            McpCapability::Operator,
        )
        .unwrap();
        // Leave the newest ones open: both states outrank the older home warn.
        if index + 10 < count {
            call(
                &other,
                "orbit.notice.close",
                json!({"dedupe_key": key, "reason": "cleared"}),
                McpCapability::Operator,
            )
            .unwrap();
        }
    }
}

#[test]
fn retained_notices_of_other_workspaces_do_not_displace_the_warn_covered_by_a_landing_stop() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::standing_warn::retained_notices_of_other_workspaces_do_not_displace_the_warn_covered_by_a_landing_stop",
    ) {
        return;
    }
    let fx = fixture();
    let mandate = mandate(&fx);
    let (holder, request) = landing_stop(&fx);
    let warns = [(warn_key(&mandate), Value::Null)];
    let entries: Vec<(&str, &str, &str)> = warns
        .iter()
        .map(|(key, _)| ("warn", key.as_str(), ASK))
        .collect();

    // The home warn is posted first, so every unrelated notice is newer.
    cycle_with(&fx, &mandate, 1, &entries, || {
        fx.agent_call(
            "orbit.notice.post",
            json!({"kind": "warn", "title": ASK, "dedupe_key": warns[0].0}),
        )
        .unwrap();
    });
    unrelated_warns(&fx, 60);
    let listing = call(
        &fx.runtime,
        "orbit.notice.list",
        json!({"status": "all", "all": true, "kind": "warn", "limit": 50}),
        McpCapability::Operator,
    )
    .unwrap();
    // The premise: a 50-row listing of the owner no longer holds the home warn.
    assert_eq!(listing["truncated"], true, "{listing}");
    assert!(
        listing["notices"]
            .as_array()
            .unwrap()
            .iter()
            .all(|notice| notice["dedupe_key"] != warns[0].0.as_str()),
        "{listing}"
    );

    cycle(&fx, &mandate, 2, &entries);
    cycle(&fx, &mandate, 3, &entries);
    let fourth = cycle(&fx, &mandate, 4, &entries);
    let entry = only(&fourth);
    assert_eq!(entry["state"], "covered", "{fourth}");
    assert_eq!(entry["detail"]["landing_stop_request"], request.as_str());
    assert_eq!(entry["detail"]["holder"], holder.as_str());
}

/// More retained notices of the mandate's own workspace than a brief may
/// quote, each with a full-size body: `closed` of them ended, the rest open.
fn retained_in_scope_notices(fx: &Fixture, count: usize, closed: usize) {
    let body = "x".repeat(4096);
    for index in 0..count {
        let key = format!("history:info-{index}");
        call(
            &fx.runtime,
            "orbit.notice.post",
            json!({"kind": "info", "title": format!("History {index}"), "body": body,
                   "dedupe_key": key}),
            McpCapability::Operator,
        )
        .unwrap();
        if index < closed {
            call(
                &fx.runtime,
                "orbit.notice.close",
                json!({"dedupe_key": key, "reason": "cleared"}),
                McpCapability::Operator,
            )
            .unwrap();
        }
    }
}

#[test]
fn retained_in_scope_notices_are_bounded_in_the_brief_and_keep_the_standing_warn_inputs_whole() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::standing_warn::retained_in_scope_notices_are_bounded_in_the_brief_and_keep_the_standing_warn_inputs_whole",
    ) {
        return;
    }
    let fx = fixture();
    let mandate = mandate(&fx);
    let (holder, request) = landing_stop(&fx);
    let warns = [(warn_key(&mandate), Value::Null)];
    let entries: Vec<(&str, &str, &str)> = warns
        .iter()
        .map(|(key, _)| ("warn", key.as_str(), ASK))
        .collect();

    // The home warn is the oldest of 60 retained notices, so a brief that
    // kept only the newest would lose it and the landing-stop coverage.
    cycle_with(&fx, &mandate, 1, &entries, || {
        fx.agent_call(
            "orbit.notice.post",
            json!({"kind": "warn", "title": ASK, "dedupe_key": warns[0].0}),
        )
        .unwrap();
    });
    retained_in_scope_notices(&fx, 60, 45);
    unrelated_warns(&fx, 60);

    cycle(&fx, &mandate, 2, &entries);
    cycle(&fx, &mandate, 3, &entries);
    let fourth = cycle_brief(&fx, &mandate, 4, &entries, json!({}), || {});
    let quoted = fourth["notices"].as_array().unwrap();
    assert!(quoted.len() <= 20, "{}", quoted.len());
    // 61 in-scope rows: the 60 retained plus the warn, and the home status line.
    let total = fourth["notices_total"].as_u64().unwrap() as usize;
    assert!(total >= 61, "{total}");
    assert_eq!(
        fourth["notices_omitted"].as_u64().unwrap() as usize,
        total - quoted.len()
    );
    assert!(
        quoted
            .iter()
            .all(|notice| notice["untrusted_body"].as_str().unwrap().chars().count() <= 600),
        "bodies are cut"
    );
    assert!(
        quoted.iter().any(|notice| notice["body_truncated"] == true),
        "a full-size body is marked cut"
    );
    // Open ones come first: no ended row precedes an open one.
    let open = quoted
        .iter()
        .take_while(|notice| notice["status"] == "open")
        .count();
    assert!(
        quoted[open..]
            .iter()
            .all(|notice| notice["status"] != "open")
    );
    assert!(
        serde_json::to_vec(quoted).unwrap().len() < 40_000,
        "the quoted notices stay far below the retained bodies' size"
    );

    // The standing-warn and landing-stop inputs still saw the whole listing.
    let entry = only(&fourth["standing_warns"]);
    assert_eq!(entry["state"], "covered", "{fourth}");
    assert_eq!(entry["detail"]["landing_stop_request"], request.as_str());
    assert_eq!(entry["detail"]["holder"], holder.as_str());
}
