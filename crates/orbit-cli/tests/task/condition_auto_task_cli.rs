//! Condition auto-tasks through the real CLI: an enable preview, an edge
//! that files one task stamped with its origin, explain's durable tracking,
//! and an operator-only, audited clear of a storm stall.

use serde_json::{Value, json};

use crate::isolated_cli_fixture::Fixture;

fn add_condition(fixture: &Fixture, name: &str, condition: Value) {
    let input = json!({
        "action": "add",
        "name": name,
        "description": "condition fixture",
        "schedule": {"condition": condition},
        "template": {
            "title": "Follow up {{subject.key}}",
            "description": "Filed for {{subject.task.title}}",
        },
        "dedupe": "always",
    })
    .to_string();
    fixture
        .command(&["tool", "run", "orbit.auto_task", "--input", &input])
        .assert()
        .success();
}

fn add_task(fixture: &Fixture, title: &str) -> String {
    let added = fixture.json(&[
        "task",
        "add",
        "--title",
        title,
        "--complexity",
        "low",
        "--acceptance-criteria",
        "Condition fixture",
        "--json",
    ]);
    added["id"].as_str().unwrap().to_string()
}

fn tag(fixture: &Fixture, id: &str, tag: &str) {
    fixture
        .command(&["task", "update", id, "--tag", tag, "--json"])
        .assert()
        .success();
}

fn tick(fixture: &Fixture, name: &str) -> Value {
    let report = fixture.json(&["clock", "tick", "--format", "json"]);
    report["reports"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == name)
        .unwrap_or_else(|| panic!("{name} reported: {report}"))
        .clone()
}

fn minted(fixture: &Fixture, name: &str) -> Vec<Value> {
    let listed = fixture.json(&[
        "task",
        "list",
        "--tag",
        &format!("auto-task:{name}"),
        "--json",
    ]);
    listed
        .as_array()
        .or_else(|| listed["tasks"].as_array())
        .cloned()
        .unwrap_or_default()
}

#[test]
fn a_task_edge_files_one_stamped_task_and_explain_tracks_it() {
    const TEST: &str =
        "condition_auto_task_cli::a_task_edge_files_one_stamped_task_and_explain_tracks_it";
    if crate::isolated_test::run_in_child(TEST) {
        return;
    }
    let fixture = Fixture::new();
    let subject = add_task(&fixture, "Ship the release notes");
    add_condition(
        &fixture,
        "release-followup",
        json!({"scope": "task", "when": "'release' in task.tags"}),
    );

    let preview = fixture.json(&[
        "auto-task",
        "enable",
        "release-followup",
        "--dry-run",
        "--json",
    ]);
    assert_eq!(preview["matched"], 0, "{preview}");
    assert_eq!(preview["refused"], false, "{preview}");
    let shown = fixture.json(&["auto-task", "show", "release-followup", "--json"]);
    assert_eq!(
        shown["enabled"], false,
        "a dry run enables nothing: {shown}"
    );

    fixture.json(&["auto-task", "enable", "release-followup", "--json"]);
    let first = tick(&fixture, "release-followup");
    assert_eq!(first["action"], "condition", "{first}");
    assert!(minted(&fixture, "release-followup").is_empty());

    tag(&fixture, &subject, "release");
    let fired = tick(&fixture, "release-followup");
    assert_eq!(fired["reason"], "fired", "{fired}");
    let tasks = minted(&fixture, "release-followup");
    assert_eq!(tasks.len(), 1, "{tasks:?}");
    let child = tasks[0]["id"].as_str().unwrap().to_string();
    assert_eq!(
        tasks[0]["title"],
        format!("[auto-task] Follow up {subject}")
    );

    let history = fixture.json(&["task", "show", &child, "--json"]);
    let origin = history["history"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["event"] == "condition_fired")
        .unwrap_or_else(|| panic!("origin stamped: {history}"));
    let origin: Value = serde_json::from_str(origin["note"].as_str().unwrap()).unwrap();
    assert_eq!(origin["trigger"], "auto-task:release-followup");
    assert_eq!(origin["depth"], 1);
    assert_eq!(origin["subject"], subject.as_str());

    // Still tagged: one edge, one task.
    tick(&fixture, "release-followup");
    assert_eq!(minted(&fixture, "release-followup").len(), 1);

    let explained = fixture.json(&["automation", "explain", "release-followup", "--json"]);
    let fires = explained["tracking"]["recent_fires"].as_array().unwrap();
    assert_eq!(fires.len(), 1, "{explained}");
    assert_eq!(fires[0]["action_id"], child.as_str());
    assert_eq!(fires[0]["state"], "acknowledged");
    let matched = explained["matches"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["subject"] == subject.as_str())
        .unwrap_or_else(|| panic!("{explained}"));
    assert_eq!(matched["arm"], "fired");

    // Explaining the condition's own minted task reports `in_prefilter: false`
    // because own tasks are excluded from evaluation.
    let own_explained = fixture.json(&[
        "automation",
        "explain",
        "release-followup",
        "--subject",
        &child,
        "--json",
    ]);
    assert_eq!(
        own_explained["subject"]["in_prefilter"], false,
        "own minted task must report in_prefilter=false: {own_explained}"
    );

    // Disabling and re-enabling keeps `self` and the subject's fired state.
    fixture.json(&["auto-task", "disable", "release-followup", "--json"]);
    tick(&fixture, "release-followup");
    fixture.json(&["auto-task", "enable", "release-followup", "--json"]);
    tick(&fixture, "release-followup");
    assert_eq!(minted(&fixture, "release-followup").len(), 1);
    let explained = fixture.json(&["automation", "explain", "release-followup", "--json"]);
    assert!(
        explained["tracking"]["self"]["last_fired"].is_string(),
        "{explained}"
    );
}

#[test]
fn excess_matches_refuse_enable_and_a_storm_stall_clears_only_by_an_operator() {
    const TEST: &str = "condition_auto_task_cli::excess_matches_refuse_enable_and_a_storm_stall_clears_only_by_an_operator";
    if crate::isolated_test::run_in_child(TEST) {
        return;
    }
    let fixture = Fixture::new();
    let tasks = [
        add_task(&fixture, "First storm subject"),
        add_task(&fixture, "Second storm subject"),
    ];
    add_condition(
        &fixture,
        "storm",
        json!({"scope": "task", "when": "'storm' in task.tags", "max_matches": 1}),
    );
    for id in &tasks {
        tag(&fixture, id, "storm");
    }
    fixture
        .command(&["auto-task", "enable", "storm", "--json"])
        .assert()
        .failure();
    let shown = fixture.json(&["auto-task", "show", "storm", "--json"]);
    assert_eq!(shown["enabled"], false, "{shown}");

    for id in &tasks {
        tag(&fixture, id, "calm");
    }
    fixture.json(&["auto-task", "enable", "storm", "--json"]);
    tick(&fixture, "storm");
    for id in &tasks {
        tag(&fixture, id, "storm");
    }
    let stalled = tick(&fixture, "storm");
    assert_eq!(stalled["reason"], "match_storm", "{stalled}");
    assert!(minted(&fixture, "storm").is_empty());

    fixture
        .command(&[
            "automation",
            "clear-stall",
            "storm",
            "--reason",
            "fixture storm",
        ])
        .assert()
        .failure();
    let explained = fixture.json(&["automation", "explain", "storm", "--json"]);
    assert_eq!(
        explained["tracking"]["stall"]["reason"], "match_storm",
        "a non-operator cannot clear a stall: {explained}"
    );
    let cleared = fixture
        .command(&[
            "automation",
            "clear-stall",
            "storm",
            "--reason",
            "fixture storm",
            "--json",
        ])
        .env("ORBIT_OPERATOR", "1")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let cleared: Value = serde_json::from_slice(&cleared).unwrap();
    assert_eq!(cleared["cleared"]["reason"], "match_storm", "{cleared}");
    let explained = fixture.json(&["automation", "explain", "storm", "--json"]);
    assert!(explained["tracking"]["stall"].is_null(), "{explained}");
}

#[test]
fn explain_uses_durable_subjects_beyond_tracking_sample() {
    const TEST: &str =
        "condition_auto_task_cli::explain_uses_durable_subjects_beyond_tracking_sample";
    if crate::isolated_test::run_in_child(TEST) {
        return;
    }
    let fixture = Fixture::new();
    let mut subjects = (0..21)
        .map(|n| {
            let id = add_task(&fixture, &format!("Tracked subject {n}"));
            tag(&fixture, &id, "tracked");
            id
        })
        .collect::<Vec<_>>();
    subjects.sort();
    add_condition(
        &fixture,
        "tracked-sample",
        json!({"scope": "task", "when": "'tracked' in task.tags", "max_matches": 21, "for_minutes": 60}),
    );
    fixture.json(&["auto-task", "enable", "tracked-sample", "--json"]);
    tick(&fixture, "tracked-sample");

    let db = rusqlite::Connection::open(fixture.root.join("orbit.db")).unwrap();
    let (consumer, raw): (String, String) = db.query_row(
        "SELECT consumer, state_json FROM automation_condition_states WHERE consumer LIKE '%/auto-task/tracked-sample'",
        [], |row| Ok((row.get(0)?, row.get(1)?)),
    ).unwrap();
    let mut state: Value = serde_json::from_str(&raw).unwrap();
    for (index, id) in subjects.iter().enumerate() {
        state["subjects"][id] =
            json!({"arm": "fired", "baselined": index == 0, "true_since": "2000-01-01T00:00:00Z"});
    }
    db.execute(
        "UPDATE automation_condition_states SET state_json=?1 WHERE consumer=?2",
        rusqlite::params![state.to_string(), consumer],
    )
    .unwrap();
    drop(db);

    let explained = fixture.json(&["automation", "explain", "tracked-sample", "--json"]);
    let tracking = explained["tracking"]["subjects"].as_array().unwrap();
    assert_eq!(tracking.len(), 20);
    assert!(!tracking.iter().any(|row| row["key"] == subjects[0]));
    let matches = explained["matches"].as_array().unwrap();
    assert_eq!(matches.len(), 20);
    let first = matches
        .iter()
        .find(|row| row["subject"] == subjects[0])
        .unwrap();
    assert_eq!(first["arm"], "fired", "{explained}");
    assert_eq!(first["true_since"], "2000-01-01T00:00:00Z");
    assert_eq!(first["hold_remaining_minutes"], 0);
}

fn condition_state(fixture: &Fixture, name: &str) -> (String, Value) {
    let db = rusqlite::Connection::open(fixture.root.join("orbit.db")).unwrap();
    let (consumer, raw): (String, String) = db
        .query_row(
            "SELECT consumer, state_json FROM automation_condition_states WHERE consumer LIKE ?1",
            rusqlite::params![format!("%/auto-task/{name}")],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    (consumer, serde_json::from_str(&raw).unwrap())
}

fn write_condition_state(fixture: &Fixture, consumer: &str, state: &Value) {
    let db = rusqlite::Connection::open(fixture.root.join("orbit.db")).unwrap();
    db.execute(
        "UPDATE automation_condition_states SET state_json=?1 WHERE consumer=?2",
        rusqlite::params![state.to_string(), consumer],
    )
    .unwrap();
}

#[test]
fn compacts_quiescent_and_expired_terminal_tasks_outside_prefilter() {
    const TEST: &str =
        "condition_auto_task_cli::compacts_quiescent_and_expired_terminal_tasks_outside_prefilter";
    if crate::isolated_test::run_in_child(TEST) {
        return;
    }
    let fixture = Fixture::new();
    add_condition(
        &fixture,
        "backlog-watch",
        json!({
            "scope": "task",
            "when": "task.status == 'backlog' && 'watch' in task.tags",
            "max_fires_per_hour": 100,
            "max_fires_per_day": 100,
        }),
    );
    fixture.json(&["auto-task", "enable", "backlog-watch", "--json"]);
    tick(&fixture, "backlog-watch");

    // Fire a backlog task, re-arm it while non-terminal, then complete it.
    let rearmed_done = add_task(&fixture, "Rearmed then completed");
    fixture.json(&[
        "task",
        "update",
        &rearmed_done,
        "--status",
        "backlog",
        "--tag",
        "watch",
        "--json",
    ]);
    assert_eq!(tick(&fixture, "backlog-watch")["reason"], "fired");
    let (_, state) = condition_state(&fixture, "backlog-watch");
    assert_eq!(state["subjects"][&rearmed_done]["arm"], "fired", "{state}");

    fixture.json(&[
        "task",
        "update",
        &rearmed_done,
        "--status",
        "in-progress",
        "--plan",
        "condition fixture",
        "--json",
    ]);
    tick(&fixture, "backlog-watch");
    let (_, state) = condition_state(&fixture, "backlog-watch");
    assert_eq!(
        state["subjects"][&rearmed_done]["arm"], "armed",
        "non-terminal task leaving the prefilter still re-arms: {state}"
    );
    assert!(
        state["subjects"][&rearmed_done]["arm_sequence"]
            .as_u64()
            .unwrap_or_default()
            >= 1,
        "{state}"
    );

    // Moving the quiescent re-armed task to done evicts it on the next pass.
    fixture.json(&[
        "task",
        "update",
        &rearmed_done,
        "--status",
        "review",
        "--json",
    ]);
    fixture.json(&[
        "task",
        "update",
        &rearmed_done,
        "--status",
        "done",
        "--execution-summary",
        "done",
        "--lands-nothing",
        "condition fixture",
        "--json",
    ]);
    tick(&fixture, "backlog-watch");
    let (_, state) = condition_state(&fixture, "backlog-watch");
    assert!(
        state["subjects"].get(&rearmed_done).is_none(),
        "quiescent re-armed done task must be compacted out: {state}"
    );

    // Directly archiving a fired task keeps its tombstone without refreshing
    // observed_at, and compacts it once past CONDITION_FIRED_RETENTION_DAYS.
    let archived_fired = add_task(&fixture, "Fired then archived");
    fixture.json(&[
        "task",
        "update",
        &archived_fired,
        "--status",
        "backlog",
        "--tag",
        "watch",
        "--json",
    ]);
    assert_eq!(tick(&fixture, "backlog-watch")["reason"], "fired");
    fixture.json(&["task", "archive", &archived_fired, "--json"]);
    tick(&fixture, "backlog-watch");
    let (_, state) = condition_state(&fixture, "backlog-watch");
    assert_eq!(
        state["subjects"][&archived_fired]["arm"], "fired",
        "{state}"
    );
    let observed_at = state["subjects"][&archived_fired]["observed_at"].clone();
    assert!(observed_at.is_string(), "{state}");

    tick(&fixture, "backlog-watch");
    let (consumer, mut state) = condition_state(&fixture, "backlog-watch");
    assert_eq!(
        state["subjects"][&archived_fired]["observed_at"], observed_at,
        "archived fired task must not be re-emitted on every pass"
    );

    state["subjects"][&archived_fired]["last_fired_at"] = json!("2000-01-01T00:00:00Z");
    state["subjects"][&archived_fired]["observed_at"] = json!("2000-01-01T00:00:00Z");
    write_condition_state(&fixture, &consumer, &state);
    let expired_tick = tick(&fixture, "backlog-watch");
    assert_eq!(expired_tick["reason"], "armed", "{expired_tick}");
    let (consumer, mut state) = condition_state(&fixture, "backlog-watch");
    assert!(
        state["subjects"].get(&archived_fired).is_none(),
        "expired archived tombstone must be compacted out: {state}"
    );

    // Saturate state.subjects with CONDITION_RETAINED_RECORDS quiescent armed
    // entries (including a real done task) and confirm ticks compact them and
    // fire a new matching task instead of deadlocking in backpressure.
    let subjects = state["subjects"].as_object_mut().unwrap();
    subjects.clear();
    subjects.insert(
        rearmed_done.clone(),
        json!({"arm": "armed", "arm_sequence": 1}),
    );
    for n in 1..1_000 {
        subjects.insert(
            format!("ORB-DEAD-{n}"),
            json!({"arm": "armed", "arm_sequence": 1}),
        );
    }
    write_condition_state(&fixture, &consumer, &state);
    let fresh = add_task(&fixture, "Fresh after compaction");
    fixture.json(&[
        "task", "update", &fresh, "--status", "backlog", "--tag", "watch", "--json",
    ]);
    tick(&fixture, "backlog-watch");
    let (_, after_compact) = condition_state(&fixture, "backlog-watch");
    assert!(
        after_compact["subjects"].get(&rearmed_done).is_none(),
        "real done task in saturated state must be evicted: {after_compact}"
    );
    assert!(
        after_compact["subjects"].as_object().unwrap().len() <= 1,
        "dead quiescent entries must be compacted out: {after_compact}"
    );
    if after_compact["subjects"].get(&fresh).is_none() {
        assert_eq!(tick(&fixture, "backlog-watch")["reason"], "fired");
    }
    assert_eq!(
        minted(&fixture, "backlog-watch").len(),
        3,
        "fresh matching task fires after compaction"
    );
}

#[test]
fn cooldown_survives_prefilter_exit_and_reentry() {
    const TEST: &str = "condition_auto_task_cli::cooldown_survives_prefilter_exit_and_reentry";
    if crate::isolated_test::run_in_child(TEST) {
        return;
    }
    let fixture = Fixture::new();
    add_condition(
        &fixture,
        "cooldown-watch",
        json!({
            "scope": "task", "when": "task.status == 'backlog' && 'watch' in task.tags",
            "cooldown_minutes": 30
        }),
    );
    fixture.json(&["auto-task", "enable", "cooldown-watch", "--json"]);
    tick(&fixture, "cooldown-watch");
    let id = add_task(&fixture, "Cooldown subject");
    fixture.json(&[
        "task", "update", &id, "--status", "backlog", "--tag", "watch", "--json",
    ]);
    assert_eq!(tick(&fixture, "cooldown-watch")["reason"], "fired");
    fixture.json(&[
        "task",
        "update",
        &id,
        "--status",
        "in-progress",
        "--plan",
        "fixture",
        "--json",
    ]);
    tick(&fixture, "cooldown-watch");
    tick(&fixture, "cooldown-watch");
    let (_, state) = condition_state(&fixture, "cooldown-watch");
    assert!(
        state["subjects"][&id]["last_fired_at"].is_string(),
        "{state}"
    );
    fixture.json(&["task", "update", &id, "--status", "backlog", "--json"]);
    tick(&fixture, "cooldown-watch");
    assert_eq!(minted(&fixture, "cooldown-watch").len(), 1);
}

#[test]
fn rearms_fired_done_and_rejected_tasks_outside_prefilter() {
    const TEST: &str =
        "condition_auto_task_cli::rearms_fired_done_and_rejected_tasks_outside_prefilter";
    if crate::isolated_test::run_in_child(TEST) {
        return;
    }
    let fixture = Fixture::new();

    // 1. A fired `done` task that drops its required tag leaves the prefilter,
    // re-arms on pass 1, is evicted on pass 2, and fires again when re-tagged.
    add_condition(
        &fixture,
        "done-release",
        json!({
            "scope": "task",
            "when": "task.status == 'done' && 'release' in task.tags",
            "max_fires_per_hour": 100,
            "max_fires_per_day": 100,
        }),
    );
    fixture.json(&["auto-task", "enable", "done-release", "--json"]);
    tick(&fixture, "done-release");

    let done_subject = add_task(&fixture, "Done release subject");
    fixture.json(&[
        "task",
        "update",
        &done_subject,
        "--status",
        "backlog",
        "--tag",
        "release",
        "--json",
    ]);
    fixture.json(&[
        "task",
        "update",
        &done_subject,
        "--status",
        "in-progress",
        "--plan",
        "condition fixture",
        "--json",
    ]);
    fixture.json(&[
        "task",
        "update",
        &done_subject,
        "--status",
        "review",
        "--json",
    ]);
    fixture.json(&[
        "task",
        "update",
        &done_subject,
        "--status",
        "done",
        "--execution-summary",
        "done",
        "--lands-nothing",
        "condition fixture",
        "--json",
    ]);
    assert_eq!(tick(&fixture, "done-release")["reason"], "fired");
    assert_eq!(minted(&fixture, "done-release").len(), 1);
    let (_, state) = condition_state(&fixture, "done-release");
    assert_eq!(state["subjects"][&done_subject]["arm"], "fired", "{state}");

    tag(&fixture, &done_subject, "other");
    tick(&fixture, "done-release");
    let (_, state) = condition_state(&fixture, "done-release");
    assert_eq!(
        state["subjects"][&done_subject]["arm"], "armed",
        "done task leaving prefilter must re-arm: {state}"
    );
    assert!(
        state["subjects"][&done_subject]["arm_sequence"]
            .as_u64()
            .unwrap_or_default()
            >= 1,
        "{state}"
    );
    tick(&fixture, "done-release");
    let (_, state) = condition_state(&fixture, "done-release");
    assert!(
        state["subjects"].get(&done_subject).is_none(),
        "re-armed done task outside prefilter must be evicted on next pass: {state}"
    );

    tag(&fixture, &done_subject, "release");
    assert_eq!(tick(&fixture, "done-release")["reason"], "fired");
    assert_eq!(
        minted(&fixture, "done-release").len(),
        2,
        "re-tagged done task must fire again after re-arm"
    );

    // 2. A fired `review` task completing directly `review -> done` re-arms on
    // pass 1 and is evicted immediately on pass 2 instead of pinning a 30-day
    // tombstone.
    add_condition(
        &fixture,
        "review-watch",
        json!({
            "scope": "task",
            "when": "task.status == 'review'",
            "max_fires_per_hour": 100,
            "max_fires_per_day": 100,
        }),
    );
    fixture.json(&["auto-task", "enable", "review-watch", "--json"]);
    tick(&fixture, "review-watch");

    let review_subject = add_task(&fixture, "Review completion subject");
    fixture.json(&[
        "task",
        "update",
        &review_subject,
        "--status",
        "backlog",
        "--json",
    ]);
    fixture.json(&[
        "task",
        "update",
        &review_subject,
        "--status",
        "in-progress",
        "--plan",
        "condition fixture",
        "--json",
    ]);
    fixture.json(&[
        "task",
        "update",
        &review_subject,
        "--status",
        "review",
        "--json",
    ]);
    assert_eq!(tick(&fixture, "review-watch")["reason"], "fired");
    let (_, state) = condition_state(&fixture, "review-watch");
    assert_eq!(
        state["subjects"][&review_subject]["arm"], "fired",
        "{state}"
    );

    fixture.json(&[
        "task",
        "update",
        &review_subject,
        "--status",
        "done",
        "--execution-summary",
        "done",
        "--lands-nothing",
        "condition fixture",
        "--json",
    ]);
    tick(&fixture, "review-watch");
    let (_, state) = condition_state(&fixture, "review-watch");
    assert_eq!(
        state["subjects"][&review_subject]["arm"], "armed",
        "review -> done task must re-arm on pass 1: {state}"
    );
    tick(&fixture, "review-watch");
    let (_, state) = condition_state(&fixture, "review-watch");
    assert!(
        state["subjects"].get(&review_subject).is_none(),
        "re-armed review -> done task must be evicted on pass 2: {state}"
    );

    // 3. A fired `backlog` task that moves directly to `rejected` re-arms on
    // pass 1, is evicted on pass 2, and fires again when reopened to `backlog`.
    add_condition(
        &fixture,
        "backlog-reopen",
        json!({
            "scope": "task",
            "when": "task.status == 'backlog' && 'watch' in task.tags",
            "max_fires_per_hour": 100,
            "max_fires_per_day": 100,
        }),
    );
    fixture.json(&["auto-task", "enable", "backlog-reopen", "--json"]);
    tick(&fixture, "backlog-reopen");

    let rejected_subject = add_task(&fixture, "Rejected reopen subject");
    fixture.json(&[
        "task",
        "update",
        &rejected_subject,
        "--status",
        "backlog",
        "--tag",
        "watch",
        "--json",
    ]);
    assert_eq!(tick(&fixture, "backlog-reopen")["reason"], "fired");
    assert_eq!(minted(&fixture, "backlog-reopen").len(), 1);
    let (_, state) = condition_state(&fixture, "backlog-reopen");
    assert_eq!(
        state["subjects"][&rejected_subject]["arm"], "fired",
        "{state}"
    );

    fixture.json(&[
        "task",
        "update",
        &rejected_subject,
        "--status",
        "rejected",
        "--json",
    ]);
    tick(&fixture, "backlog-reopen");
    let (_, state) = condition_state(&fixture, "backlog-reopen");
    assert_eq!(
        state["subjects"][&rejected_subject]["arm"], "armed",
        "rejected task outside prefilter must re-arm: {state}"
    );
    tick(&fixture, "backlog-reopen");
    let (_, state) = condition_state(&fixture, "backlog-reopen");
    assert!(
        state["subjects"].get(&rejected_subject).is_none(),
        "re-armed rejected task must be evicted on next pass: {state}"
    );

    fixture.json(&[
        "task",
        "update",
        &rejected_subject,
        "--status",
        "backlog",
        "--json",
    ]);
    assert_eq!(tick(&fixture, "backlog-reopen")["reason"], "fired");
    assert_eq!(
        minted(&fixture, "backlog-reopen").len(),
        2,
        "reopened rejected -> backlog task must fire again"
    );
}
