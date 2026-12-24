//! [ORB-36562] An `--auto-fix` drain pass revisits a stopped delivery's pull
//! request whose head failed as its base did, once the base turns green: a
//! clean pull request is refreshed onto the base tip through the audited
//! refresh, once per head and base tip, and a conflicting one behind a held
//! successor is repaired through the newest delivery that opened it. A red
//! base waits without spending a repair; an unrelated failure, a changed
//! head, a stopped drain and an opted-out task keep their ordinary handling.

use orbit_core::runtime::task_pr_forge::BaseBranchChecks;
use orbit_types::workflow::{CI_BASE_SUSPECT_EVENT, PR_AUTO_FIX_BASE_RED_EVENT};

use super::*;

const SHARD: &str = "Test shard 1/3";

const CLIPPY: &str = "Check / Clippy / Test";

/// Records `head` of `leaf`'s pull request failing as its base does: a
/// base-red hold that names no check (as a poll records it) and a
/// base-suspect record naming the shard's `workflow / job` label.
fn record_inherited(fx: &Fixture, leaf: &Leaf, head: &str, whole_head: bool) {
    let mut entries = vec![history_entry(
        CI_BASE_SUSPECT_EVENT,
        json!({"base": "base-0", "head": head, "check": format!("CI / {SHARD}"),
            "signature": "fail sandbox_profile_goldens", "pr_number": leaf.number,
            "reason": "base-suspect: the same check fails on the base"})
        .to_string(),
    )];
    if whole_head {
        entries.push(history_entry(
            PR_AUTO_FIX_BASE_RED_EVENT,
            json!({"failed_head": head,
                "reason": "base_red: the same signature fails on base base-0"})
            .to_string(),
        ));
    }
    append_history(&fx.runtime, &leaf.task, entries);
}

/// The forge reports the base branch at `tip`, green or red.
fn base(fx: &Fixture, tip: &str, green: bool) {
    fx.forge.0.lock().unwrap().base = Some(BaseBranchChecks {
        tip_sha: tip.to_string(),
        green,
    });
}

fn refreshes(fx: &Fixture) -> Vec<(u64, String, String, String)> {
    fx.forge.0.lock().unwrap().refreshes.clone()
}

/// The `pr_inherited_refresh` records of `task`, oldest first.
fn refresh_records(fx: &Fixture, task: &str) -> Vec<Value> {
    task::get_task_history(fx.runtime.stored(), task)
        .unwrap()
        .iter()
        .filter(|entry| entry.event == "pr_inherited_refresh")
        .map(|entry| serde_json::from_str(entry.note.as_deref().unwrap()).unwrap())
        .collect()
}

/// A requeued successor of `leaf` that held before it published, leaving the
/// task `in-progress` with nothing running; `claimed` when it took the
/// task's binding before it held.
fn held_successor(fx: &Fixture, leaf: &Leaf, claimed: bool) -> String {
    let input = json!({"task_ids": [leaf.task], "completion": "review", "auto_fix": false});
    let run = fx
        .jobs
        .insert_job_run("task_pr_pipeline", 1, Utc::now(), Some(input.clone()), None)
        .unwrap()
        .run_id;
    fx.jobs
        .write_run_state(
            &run,
            &PipelineState::new(run.clone(), "task_pr_pipeline".into(), input),
        )
        .unwrap();
    fx.hold_at(
        &run,
        0,
        "candidate_resume_refused",
        "source repair refused: published candidate lacks a unique requeue binding",
        Utc::now(),
    );
    apply_update(
        &fx.runtime,
        &leaf.task,
        TaskAutomationUpdate {
            status: Some(TaskStatus::InProgress),
            job_run_id: claimed.then(|| run.clone()),
            ..Default::default()
        },
    );
    run
}

#[test]
fn an_inherited_failure_waits_on_a_red_base_and_is_refreshed_once_it_turns_green() {
    let fx = fixture();
    let drain = fx.drain();
    let leaf = fx.stopped_leaf(141, "review", Shelf::Review);
    fx.blocked(&leaf, PUBLISHED, BOT, false, &[SHARD, CLIPPY]);
    record_inherited(&fx, &leaf, PUBLISHED, true);

    // Red: the pass waits and spends neither a repair nor a refresh.
    base(&fx, "base-1", false);
    let pass = fx.pass(&drain, "review", true);
    assert_skip_with(
        &pass,
        &leaf.task,
        "base_red",
        &["base-1", "spends no repair"],
    );
    fx.assert_not_resumed(&leaf);
    assert!(refreshes(&fx).is_empty(), "{pass}");

    // Green: one audited refresh onto the base tip, no repair agent.
    base(&fx, "base-2", true);
    let pass = fx.pass(&drain, "review", true);
    let started = started_of(&pass, &leaf.task);
    assert_eq!(started["action"], "inherited_refresh", "{pass}");
    assert_eq!(started["head_sha"], PUBLISHED);
    assert_eq!(started["base_sha"], "base-2");
    assert_eq!(started["new_head_sha"], format!("{PUBLISHED}-refreshed"));
    assert!(
        started["seconds_to_new_checks"].as_i64().unwrap() >= 0,
        "{started}"
    );
    assert!(started["checks_started_at"].is_string(), "{started}");
    fx.assert_not_resumed(&leaf);
    assert_eq!(
        refreshes(&fx),
        vec![(141, leaf.head.clone(), "main".into(), PUBLISHED.into())]
    );
    let records = refresh_records(&fx, &leaf.task);
    let phases: Vec<&str> = records
        .iter()
        .map(|record| record["phase"].as_str().unwrap())
        .collect();
    assert_eq!(phases, ["reserved", "updated"], "{records:?}");
    assert_eq!(records[1]["drain_run_id"], drain.as_str());

    // The refreshed head carries no inherited record: nothing more is sent.
    let pass = fx.pass(&drain, "review", true);
    assert_not_started(&pass, &leaf.task);
    assert_eq!(refreshes(&fx).len(), 1, "{pass}");
}

#[test]
fn a_head_is_refreshed_at_most_once_per_base_tip() {
    let fx = fixture();
    let drain = fx.drain();
    let leaf = fx.stopped_leaf(142, "review", Shelf::Review);
    fx.blocked(&leaf, PUBLISHED, BOT, false, &[SHARD]);
    record_inherited(&fx, &leaf, PUBLISHED, false);
    fx.forge.0.lock().unwrap().refresh_refusal = Some("branch protection".into());
    base(&fx, "base-1", true);

    let pass = fx.pass(&drain, "review", true);
    assert_skip_with(&pass, &leaf.task, "refresh_refused", &["branch protection"]);
    let pass = fx.pass(&drain, "review", true);
    assert_skip(&pass, &leaf.task, "already_refreshed");
    assert_eq!(refreshes(&fx).len(), 1, "{pass}");
    fx.assert_not_resumed(&leaf);

    // A newer green base tip earns the same head one more refresh.
    base(&fx, "base-2", true);
    fx.pass(&drain, "review", true);
    assert_eq!(refreshes(&fx).len(), 2);
}

/// An earlier refresh record that cannot be read may be of this head and
/// base, so nothing is sent.
#[test]
fn an_unreadable_refresh_record_refuses_the_refresh() {
    let fx = fixture();
    let drain = fx.drain();
    let leaf = fx.stopped_leaf(149, "review", Shelf::Review);
    fx.blocked(&leaf, PUBLISHED, BOT, false, &[SHARD]);
    record_inherited(&fx, &leaf, PUBLISHED, false);
    base(&fx, "base-1", true);
    let record = history_entry("pr_inherited_refresh", r#"{"phase":"reserved"}"#.into());
    append_history(&fx.runtime, &leaf.task, vec![record.clone()]);

    let pass = fx.pass(&drain, "review", true);
    assert_skip_with(
        &pass,
        &leaf.task,
        "store_unreadable",
        &["pr_inherited_refresh", &record.at.to_rfc3339()],
    );
    assert!(refreshes(&fx).is_empty(), "{pass}");
    fx.assert_not_resumed(&leaf);
}

#[test]
fn unrelated_failures_and_changed_heads_take_the_ordinary_repair() {
    let fx = fixture();
    let drain = fx.drain();
    base(&fx, "base-1", true);
    // Only the shard is named, so a lint failure beside it is the candidate's.
    let unrelated = fx.stopped_leaf(143, "review", Shelf::Review);
    fx.blocked(&unrelated, PUBLISHED, BOT, false, &[SHARD, "Lint"]);
    record_inherited(&fx, &unrelated, PUBLISHED, false);
    // The head moved since its failure was recorded as inherited.
    let moved = fx.stopped_leaf(144, "review", Shelf::Review);
    fx.blocked(&moved, "moved-head", BOT, false, &[SHARD]);
    record_inherited(&fx, &moved, PUBLISHED, true);

    let pass = fx.pass(&drain, "review", true);
    for leaf in [&unrelated, &moved] {
        let started = started_of(&pass, &leaf.task);
        assert_eq!(started["blocker"], "failed_checks", "{pass}");
        assert!(started.get("action").is_none(), "{started}");
        fx.assert_resumed(leaf, 1);
    }
    assert!(refreshes(&fx).is_empty(), "{pass}");
}

#[test]
fn a_held_successor_routes_a_clean_pull_request_to_refresh_and_a_conflict_to_repair() {
    let fx = fixture();
    let drain = fx.drain();
    let clean = fx.stopped_leaf(145, "review", Shelf::Requeued);
    fx.blocked(&clean, PUBLISHED, BOT, false, &[SHARD, CLIPPY]);
    record_inherited(&fx, &clean, PUBLISHED, true);
    let clean_successor = held_successor(&fx, &clean, true);
    let conflicting = fx.stopped_leaf(146, "review", Shelf::Requeued);
    fx.blocked(&conflicting, PUBLISHED, BOT, true, &[SHARD]);
    record_inherited(&fx, &conflicting, PUBLISHED, true);
    let conflict_successor = held_successor(&fx, &conflicting, false);
    let bound = fx.stopped_leaf(147, "review", Shelf::Requeued);
    fx.blocked(&bound, PUBLISHED, BOT, true, &[SHARD]);
    record_inherited(&fx, &bound, PUBLISHED, true);
    let bound_successor = held_successor(&fx, &bound, true);
    let unrelated = fx.stopped_leaf(148, "review", Shelf::Requeued);
    fx.blocked(&unrelated, PUBLISHED, BOT, false, &["Lint"]);
    record_inherited(&fx, &unrelated, PUBLISHED, false);
    held_successor(&fx, &unrelated, true);

    // While the base is red, even the conflict waits behind its successor.
    base(&fx, "base-1", false);
    let pass = fx.pass(&drain, "review", true);
    assert_skip(&pass, &clean.task, "base_red");
    assert_skip(&pass, &conflicting.task, "base_red");
    fx.assert_not_resumed(&conflicting);

    base(&fx, "base-2", true);
    let pass = fx.pass(&drain, "review", true);
    let refreshed = started_of(&pass, &clean.task);
    assert_eq!(refreshed["action"], "inherited_refresh", "{pass}");
    assert_eq!(refreshed["source_run_id"], clean.run);
    assert_eq!(refreshed["held_successor"], clean_successor);
    assert_eq!(refreshes(&fx).len(), 1);

    // The newest delivery that opened the pull request repairs the conflict.
    let repaired = started_of(&pass, &conflicting.task);
    assert_eq!(repaired["blocker"], "conflict", "{pass}");
    assert_eq!(repaired["source_run_id"], conflicting.run);
    assert_eq!(repaired["reason"], "inherited_base_cleared");
    let retries = fx.retries(&conflicting.run);
    assert_eq!(retries.len(), 1, "{pass}");
    let marker = &retries[0].input.as_ref().unwrap()["out_of_run_auto_fix"];
    assert_eq!(marker["held_successor"], conflict_successor, "{marker}");

    // A successor that took the task's binding keeps it.
    assert_skip_with(
        &pass,
        &bound.task,
        "successor_bound",
        &["base turned green", &bound_successor, "foreign claim"],
    );
    fx.assert_not_resumed(&bound);

    assert_skip_with(
        &pass,
        &unrelated.task,
        "held_successor",
        &["Lint", "no delivery recorded as inherited"],
    );
    fx.assert_not_resumed(&unrelated);
}

#[test]
fn a_conflict_without_a_held_successor_is_repaired_while_the_base_is_red() {
    let fx = fixture();
    let drain = fx.drain();
    let leaf = fx.stopped_leaf(151, "review", Shelf::Review);
    fx.blocked(&leaf, PUBLISHED, BOT, true, &[SHARD]);
    record_inherited(&fx, &leaf, PUBLISHED, true);

    // No held successor stands in: the conflict is repaired at once, whatever
    // the base reports, with the ordinary repair reason.
    base(&fx, "base-1", false);
    let pass = fx.pass(&drain, "review", true);
    let repaired = started_of(&pass, &leaf.task);
    assert_eq!(repaired["blocker"], "conflict", "{pass}");
    assert_eq!(repaired["source_run_id"], leaf.run, "{pass}");
    assert!(
        repaired.get("reason").is_none() || repaired["reason"].is_null(),
        "{repaired}"
    );
    fx.assert_resumed(&leaf, 1);
    assert!(refreshes(&fx).is_empty(), "{pass}");
}

#[test]
fn a_stopped_drain_and_an_opted_out_task_refresh_nothing() {
    let fx = fixture();
    let drain = fx.drain();
    base(&fx, "base-1", true);
    let opted_out = fx.stopped_leaf(149, "review", Shelf::OptedOut);
    fx.blocked(&opted_out, PUBLISHED, BOT, false, &[SHARD]);
    record_inherited(&fx, &opted_out, PUBLISHED, true);
    let leaf = fx.stopped_leaf(150, "review", Shelf::Review);
    fx.blocked(&leaf, PUBLISHED, BOT, false, &[SHARD]);
    record_inherited(&fx, &leaf, PUBLISHED, true);

    // Without --auto-fix nothing is routed.
    let pass = fx.pass(&drain, "review", false);
    assert_eq!(pass["auto_fix"]["hold_reason"], "auto_fix_not_granted");
    // A drain told to stop admitting starts nothing out of run.
    fx.jobs
        .update_run_state(&drain, &mut |_, state| {
            state.set_drain_admissions_stop("human:operator".into(), None);
            Ok(())
        })
        .unwrap();
    let stopped = fx.pass(&drain, "review", true);
    assert!(stopped.get("auto_fix").is_none(), "{stopped}");
    assert!(refreshes(&fx).is_empty());

    let drain = fx.drain();
    let pass = fx.pass(&drain, "review", true);
    assert_skip(&pass, &opted_out.task, "opted_out");
    assert_eq!(started_of(&pass, &leaf.task)["action"], "inherited_refresh");
    assert_eq!(refreshes(&fx).len(), 1);
}
