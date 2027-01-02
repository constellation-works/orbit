//! [ORB-16723, ORB-40870] An operator's comment reaches a task an execution
//! claim protects, so mid-run steering can deliver it to the claimed leaf;
//! under a `handed_off` claim, an operator's `post-deploy: met|failed <N>`
//! comment with evidence also records one typed `post_deploy_recorded` entry
//! for an owed criterion. Every other unscoped write stays refused by the
//! claim fence: a comment combined with any other change, a post-deploy record
//! before `handed_off` or for an unowed criterion, any write from an agent or
//! run identity, and a write aimed at another workspace's task.

use chrono::Utc;
use orbit_core::app::task::{self, DashboardAction, DashboardWrite};
use orbit_core::app::{DashboardOrigin, Session};
use orbit_core::composition::core_for_session;
use orbit_core::runtime::Run;
use orbit_core::runtime::context::ActorIdentity;
use orbit_core::test_support::fixture_engine::RunLifecycle;
use orbit_core::test_support::fixture_engine::TaskAutomationUpdate;
use orbit_types::task::{TaskDecision, TaskHistoryEntry, TaskStatus};
use orbit_types::workflow::{
    OwedCriterion, POST_DEPLOY_OWED_EVENT, POST_DEPLOY_RECORDED_EVENT, PostDeployOwed,
};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;

use crate::isolated_cli_fixture::Fixture;

const CLAIMING_RUN: &str = "jrun-follower-claim";

const FENCE: &str = "active execution claim requires a claim-scoped mutation";

/// Arguments added to a comment update, and the environment it runs under.
type Refusal<'a> = (&'a [&'a str], &'a [(&'a str, &'a str)]);

/// Put `id` under a follower's execution claim in `phase`, with the claim row
/// in the owner's coordination journal.
fn claim_with_phase(runtime: &Run, id: &str, phase: &str, target_status: TaskStatus) {
    let claim_id = format!("claim-{id}");
    let request_id = format!("request-{id}");
    orbit_core::test_support::EngineHost::new(runtime)
        .apply_task_automation_update(
            id,
            TaskAutomationUpdate {
                expected_status: Some(TaskStatus::Proposed),
                status: Some(target_status),
                status_event: Some("pulled_by".into()),
                status_note: Some(
                    json!({
                        "machine_id": "follower-mac",
                        "run_context": {"run_id": CLAIMING_RUN},
                        "claim_id": claim_id,
                        "request_id": request_id,
                    })
                    .to_string(),
                ),
                ..Default::default()
            },
        )
        .unwrap();
    let claim = json!({
        "claim_id": claim_id,
        "task_id": id,
        "request_id": request_id,
        "executed_on": {"machine_id": "follower-mac", "machine_name": null},
        "run_context": {
            "run_id": CLAIMING_RUN,
            "job_name": "task_claimed_pr_pipeline",
            "machine_name": null
        },
        "footprint": [],
        "reservation_id": format!("reservation-{id}"),
        "reservation_expires_at": "2099-01-01T00:00:00Z",
        "phase": phase
    });
    rusqlite::Connection::open(runtime.base().global_root().join("orbit.db"))
        .unwrap()
        .execute(
            "INSERT INTO task_coordination_rows(workspace_id, kind, row_id, payload_json, journal_id, created_at)
             VALUES (?1, 'distributed-execution-claim-v1', ?2, ?3, 'fixture', ?4)",
            rusqlite::params![
                runtime.base().workspace_id().unwrap(),
                claim_id,
                claim.to_string(),
                chrono::Utc::now().to_rfc3339()
            ],
        )
        .unwrap();
}

/// Put `id` under a follower's live execution claim, as the owner's pull
/// admission leaves it: in progress, `pulled_by` the claim, with the claim
/// row in the owner's coordination journal.
fn claim(runtime: &Run, id: &str) {
    claim_with_phase(runtime, id, "claimed", TaskStatus::InProgress);
}

/// Record a system `post_deploy_owed` entry for criterion 1 on `id`.
fn owe_criterion_1(runtime: &Run, id: &str) {
    let owed = PostDeployOwed {
        run_id: CLAIMING_RUN.into(),
        criteria: vec![OwedCriterion {
            criterion: 1,
            host: "hm_owner".into(),
            command: "measure-live".into(),
            target: "p95 <= 150 ms".into(),
            candidate_evidence: String::new(),
        }],
    };
    orbit_core::test_support::EngineHost::new(runtime)
        .apply_task_automation_update(
            id,
            TaskAutomationUpdate {
                append_history: vec![
                    TaskHistoryEntry::new(Utc::now(), "system", POST_DEPLOY_OWED_EVENT)
                        .with_note(Some(serde_json::to_string(&owed).unwrap()))
                        .with_decision(Some(TaskDecision::PostDeployOwed(owed))),
                ],
                ..Default::default()
            },
        )
        .unwrap();
}

/// Every coordination row the owner holds: claims, receipts, reservations.
fn coordination(runtime: &Run) -> Vec<(String, String, String)> {
    let connection =
        rusqlite::Connection::open(runtime.base().global_root().join("orbit.db")).unwrap();
    let mut statement = connection
        .prepare(
            "SELECT kind, row_id, payload_json FROM task_coordination_rows
             WHERE workspace_id = ?1 ORDER BY kind, row_id",
        )
        .unwrap();
    statement
        .query_map([runtime.base().workspace_id().unwrap()], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

/// The task projection with the fields a comment is allowed to change taken
/// out: its comment log and the envelope's `updated_at`.
fn without_comments(mut task: Value) -> Value {
    let object = task.as_object_mut().unwrap();
    object.remove("comments");
    object.remove("updated_at");
    task
}

/// `args` under `env` keeps the claim fence's refusal and writes nothing.
fn assert_fenced(fixture: &Fixture, id: &str, args: &[&str], env: &[(&str, &str)], before: &Value) {
    let mut command = fixture.command(args);
    for (name, value) in env {
        command.env(name, value);
    }
    let refused = command.output().unwrap();
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(
        !refused.status.success() && stderr.contains(FENCE) && stderr.contains(CLAIMING_RUN),
        "{args:?} {env:?} must keep the claim fence's refusal: {stderr}"
    );
    assert_eq!(
        fixture.json(&["task", "show", id, "--json"]),
        *before,
        "{args:?} {env:?} wrote nothing"
    );
}

#[test]
fn an_operator_comment_lands_under_an_execution_claim_and_nothing_else_does() {
    if crate::isolated_test::run_in_child(
        "claimed_operator_comment::an_operator_comment_lands_under_an_execution_claim_and_nothing_else_does",
    ) {
        return;
    }
    let fixture = Fixture::new();
    let shown = fixture.json(&["workspace", "show", "--format", "json"]);
    let runtime = orbit_core::runtime::with_actor(
        orbit_core::composition::from_roots(
            &fixture.root,
            Path::new(shown["orbit_root"].as_str().unwrap()),
        )
        .unwrap(),
        ActorIdentity::human("claim-fixture"),
    );
    let id = fixture.json(&["task", "list", "--json"])[0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    fixture.json(&[
        "task",
        "update",
        &id,
        "--plan",
        "Run under the claim.",
        "--json",
    ]);
    claim(&runtime, &id);
    let journal = coordination(&runtime);
    let before = fixture.json(&["task", "show", &id, "--json"]);
    assert_eq!(before["status"], "in-progress");
    let comments_before = before["comments"].as_array().unwrap().len();

    // A comment that also changes the task, or any write from an agent
    // identity or the agent tool route, is refused by the fence unchanged.
    let refused: [Refusal; 5] = [
        (&["--tag", "late"], &[]),
        (&["--title", "Renamed"], &[("ORBIT_OPERATOR", "1")]),
        (&["--status", "review"], &[("ORBIT_OPERATOR", "1")]),
        (&[], &[("ORBIT_AGENT_NAME", "claude")]),
        (&[], &[("ORBIT_TASK_ACTOR_KIND", "agent")]),
    ];
    for (extra, env) in refused {
        let mut args = vec!["task", "update", &id, "--comment", "must not persist"];
        args.extend_from_slice(extra);
        assert_fenced(&fixture, &id, &args, env, &before);
    }
    let input = json!({"id": id, "comment": "must not persist"}).to_string();
    assert_fenced(
        &fixture,
        &id,
        &["tool", "run", "orbit.task.update", "--input", &input],
        &[],
        &before,
    );

    // A dashboard without an operator session is no exception, whatever label
    // its comment carries.
    let press = |operator, message: &str| {
        let write = DashboardWrite {
            verb: "comment",
            target_id: None,
            caller: None,
            role: None,
            model: None,
            detail: json!({}),
            origin: DashboardOrigin::default(),
            action: DashboardAction::Comment {
                id: id.clone(),
                message: message.into(),
                author: "human".into(),
            },
        };
        let core = core_for_session(runtime.clone(), Session::new(operator));
        task::exec(&core, task::Command::dashboard(write)).map(|_| ())
    };
    let refused = press(false, "must not persist").unwrap_err().to_string();
    assert!(refused.contains(FENCE), "{refused}");
    assert_eq!(fixture.json(&["task", "show", &id, "--json"]), before);

    if crate::confined_answer::defer_confined_answer(
        "claimed_operator_comment::an_operator_comment_lands_under_an_execution_claim_and_nothing_else_does",
    ) {
        return;
    }

    // The operator's comment alone lands: exactly one comment, nothing else
    // on the task or in the claim journal.
    let steer = "STEER: keep the flag name stable.";
    fixture.json_as_operator(&["task", "update", &id, "--comment", steer, "--json"]);
    let after = fixture.json(&["task", "show", &id, "--json"]);
    let comments = after["comments"].as_array().unwrap();
    assert_eq!(comments.len(), comments_before + 1, "{after}");
    assert_eq!(comments.last().unwrap()["message"], steer);
    assert_eq!(
        without_comments(after.clone()),
        without_comments(before),
        "a comment changes no other task field, history or status"
    );
    press(true, "STEER: from the dashboard.").unwrap();
    let after = fixture.json(&["task", "show", &id, "--json"]);
    assert_eq!(
        after["comments"].as_array().unwrap().len(),
        comments_before + 2,
        "{after}"
    );
    assert_eq!(
        coordination(&runtime),
        journal,
        "a comment leaves the claim, its receipt and reservation untouched"
    );
}

/// The task projection with the fields a post-deploy record is allowed to
/// change taken out: its comments, history, owed_criteria and `updated_at`.
fn without_post_deploy_log(mut task: Value) -> Value {
    let object = task.as_object_mut().unwrap();
    object.remove("comments");
    object.remove("history");
    object.remove("owed_criteria");
    object.remove("updated_at");
    task
}

#[test]
fn a_handed_off_claim_admits_operator_post_deploy_records_and_refuses_all_other_writes() {
    if crate::isolated_test::run_in_child(
        "claimed_operator_comment::a_handed_off_claim_admits_operator_post_deploy_records_and_refuses_all_other_writes",
    ) {
        return;
    }
    let fixture = Fixture::new();
    let shown = fixture.json(&["workspace", "show", "--format", "json"]);
    let runtime = orbit_core::runtime::with_actor(
        orbit_core::composition::from_roots(
            &fixture.root,
            Path::new(shown["orbit_root"].as_str().unwrap()),
        )
        .unwrap(),
        ActorIdentity::human("claim-fixture"),
    );
    let id = fixture.json(&["task", "list", "--json"])[0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let dep = fixture.json(&[
        "task",
        "add",
        "--title",
        "Dependency target",
        "--complexity",
        "low",
        "--acceptance-criteria",
        "Exists",
        "--json",
    ])["id"]
        .as_str()
        .unwrap()
        .to_string();
    fixture.json(&[
        "task",
        "update",
        &id,
        "--plan",
        "Hand off with owed measurement.",
        "--json",
    ]);
    owe_criterion_1(&runtime, &id);
    claim_with_phase(&runtime, &id, "handed_off", TaskStatus::Review);

    let journal = coordination(&runtime);
    let before = fixture.json(&["task", "show", &id, "--json"]);
    assert_eq!(before["status"], "review");
    let comments_before = before["comments"].as_array().unwrap().len();
    let history_before = before["history"].as_array().unwrap().len();

    // A caller nothing identifies, agent/run identities, the agent tool route
    // and compound mutations all stay refused by the claim fence and write
    // nothing.
    let fenced_cases: [Refusal; 10] = [
        (&[], &[]),
        (&[], &[("ORBIT_AGENT_NAME", "claude")]),
        (&[], &[("ORBIT_TASK_ACTOR_KIND", "agent")]),
        (&[], &[("ORBIT_MANAGED_RUN_CONTEXT", "1")]),
        (&["--status", "done"], &[("ORBIT_OPERATOR", "1")]),
        (&["--title", "Renamed"], &[("ORBIT_OPERATOR", "1")]),
        (&["--tag", "late"], &[("ORBIT_OPERATOR", "1")]),
        (&["--dependency", &dep], &[("ORBIT_OPERATOR", "1")]),
        (&["--crew", "sol"], &[("ORBIT_OPERATOR", "1")]),
        (&["--context", "file:README.md"], &[("ORBIT_OPERATOR", "1")]),
    ];
    for (extra, env) in fenced_cases {
        let mut args = vec![
            "task",
            "update",
            &id,
            "--comment",
            "post-deploy: met 1\np95 was 110 ms",
        ];
        args.extend_from_slice(extra);
        assert_fenced(&fixture, &id, &args, env, &before);
    }
    let tool_input = json!({"id": id, "comment": "post-deploy: met 1\np95 was 110 ms"}).to_string();
    assert_fenced(
        &fixture,
        &id,
        &["tool", "run", "orbit.task.update", "--input", &tool_input],
        &[],
        &before,
    );

    if crate::confined_answer::defer_confined_answer(
        "claimed_operator_comment::a_handed_off_claim_admits_operator_post_deploy_records_and_refuses_all_other_writes",
    ) {
        return;
    }

    // Unowed criterion and missing evidence are refused and write nothing.
    for (comment, needle) in [
        ("post-deploy: met 2\np95 was 110 ms", "owes no criterion 2"),
        ("post-deploy: met 1", "requires the measurement's evidence"),
    ] {
        let refused = fixture
            .command(&["task", "update", &id, "--comment", comment])
            .env("ORBIT_OPERATOR", "1")
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&refused.stderr);
        assert!(
            !refused.status.success() && stderr.contains(needle),
            "{comment:?} must be refused with `{needle}`: {stderr}"
        );
        assert_eq!(fixture.json(&["task", "show", &id, "--json"]), before);
    }

    // A write aimed at this task from another workspace registered in the same
    // Orbit root is refused and touches neither the task nor its claim.
    let other_repo = fixture._temp.path().join("other-repo");
    fs::create_dir_all(&other_repo).unwrap();
    assert!(
        crate::git_repo::command()
            .args(["init", "--quiet"])
            .current_dir(&other_repo)
            .output()
            .unwrap()
            .status
            .success()
    );
    fixture
        .command(&["workspace", "init", "--name", "other-ws"])
        .current_dir(&other_repo)
        .assert()
        .success();
    let cross_ws = fixture
        .command(&[
            "task",
            "update",
            &id,
            "--comment",
            "post-deploy: met 1\np95 was 110 ms",
        ])
        .env("ORBIT_OPERATOR", "1")
        .current_dir(&other_repo)
        .output()
        .unwrap();
    assert!(
        !cross_ws.status.success(),
        "another workspace must not write this task: {}",
        String::from_utf8_lossy(&cross_ws.stdout)
    );
    assert_eq!(fixture.json(&["task", "show", &id, "--json"]), before);
    assert_eq!(coordination(&runtime), journal);

    // A claim in a phase before `handed_off` refuses the post-deploy record
    // even when criterion 1 is already owed.
    for phase in ["claimed", "running", "repair_pending"] {
        let other = fixture.json(&[
            "task",
            "add",
            "--title",
            &format!("Phase {phase}"),
            "--complexity",
            "low",
            "--acceptance-criteria",
            "Measure after deploy",
            "--plan",
            "Run under the claim.",
            "--json",
        ])["id"]
            .as_str()
            .unwrap()
            .to_string();
        owe_criterion_1(&runtime, &other);
        claim_with_phase(&runtime, &other, phase, TaskStatus::InProgress);
        let other_before = fixture.json(&["task", "show", &other, "--json"]);
        assert_fenced(
            &fixture,
            &other,
            &[
                "task",
                "update",
                &other,
                "--comment",
                "post-deploy: met 1\np95 was 110 ms",
            ],
            &[("ORBIT_OPERATOR", "1")],
            &other_before,
        );
    }

    // With the `handed_off` claim open, `post-deploy: failed 1` then
    // `post-deploy: met 1` each land as one comment + one typed
    // `post_deploy_recorded` entry, leaving status and claim untouched.
    let journal_after_phases = coordination(&runtime);
    fixture.json_as_operator(&[
        "task",
        "update",
        &id,
        "--comment",
        "post-deploy: failed 1\np95 was 210 ms",
        "--json",
    ]);
    let after_failed = fixture.json(&["task", "show", &id, "--json"]);
    assert_eq!(
        after_failed["comments"].as_array().unwrap().len(),
        comments_before + 1
    );
    assert_eq!(
        after_failed["history"].as_array().unwrap().len(),
        history_before + 1
    );
    assert_eq!(after_failed["owed_criteria"][0]["state"], "failed");
    assert_eq!(after_failed["status"], "review");

    fixture.json_as_operator(&[
        "task",
        "update",
        &id,
        "--comment",
        "post-deploy: met 1\np95 was 110 ms",
        "--json",
    ]);
    let after_met = fixture.json(&["task", "show", &id, "--json"]);
    assert_eq!(
        after_met["comments"].as_array().unwrap().len(),
        comments_before + 2
    );
    let history = after_met["history"].as_array().unwrap();
    assert_eq!(history.len(), history_before + 2);
    let last_event = history.last().unwrap();
    assert_eq!(last_event["event"], POST_DEPLOY_RECORDED_EVENT);
    assert_eq!(last_event["decision"]["kind"], "post_deploy_result");
    assert_eq!(last_event["decision"]["criterion"], 1);
    assert_eq!(last_event["decision"]["outcome"], "met");
    assert_eq!(last_event["decision"]["evidence"], "p95 was 110 ms");
    assert_eq!(after_met["owed_criteria"][0]["state"], "met");
    assert_eq!(after_met["status"], "review");
    assert_eq!(
        without_post_deploy_log(after_met),
        without_post_deploy_log(before),
        "post-deploy record changes no other task field or status"
    );
    assert_eq!(
        coordination(&runtime),
        journal_after_phases,
        "post-deploy record leaves the claim and reservation untouched"
    );
}

/// The task projection without what a hold change may change: the hold, the
/// `no-drain` tag, the history and `updated_at`.
fn without_hold(mut task: Value) -> Value {
    let object = task.as_object_mut().unwrap();
    for field in ["hold", "history", "updated_at", "readiness"] {
        object.remove(field);
    }
    if let Some(tags) = object.get_mut("tags").and_then(Value::as_array_mut) {
        tags.retain(|tag| tag != "no-drain");
    }
    task
}

#[test]
fn an_operator_sets_and_releases_a_hold_alone_under_an_execution_claim() {
    if crate::isolated_test::run_in_child(
        "claimed_operator_comment::an_operator_sets_and_releases_a_hold_alone_under_an_execution_claim",
    ) {
        return;
    }
    let fixture = Fixture::new();
    let shown = fixture.json(&["workspace", "show", "--format", "json"]);
    let runtime = orbit_core::runtime::with_actor(
        orbit_core::composition::from_roots(
            &fixture.root,
            Path::new(shown["orbit_root"].as_str().unwrap()),
        )
        .unwrap(),
        ActorIdentity::human("claim-fixture"),
    );
    let id = fixture.json(&["task", "list", "--json"])[0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    fixture.json(&[
        "task",
        "update",
        &id,
        "--plan",
        "Run under the claim.",
        "--json",
    ]);
    claim(&runtime, &id);
    let journal = coordination(&runtime);
    let before = fixture.json(&["task", "show", &id, "--json"]);

    let set = [
        "--hold-reason",
        "Wait for the vendor",
        "--hold-until",
        "Release is confirmed",
    ];
    // A hold with any other field, or from an agent, keeps the refusal.
    let operator: &[(&str, &str)] = &[("ORBIT_OPERATOR", "1")];
    let refused: [Refusal; 7] = [
        (&["--comment", "why"], operator),
        (&["--title", "Renamed"], operator),
        (&["--tag", "late"], operator),
        (&["--status", "review"], operator),
        (&["--plan", "Another plan."], operator),
        (&[], &[("ORBIT_AGENT_NAME", "claude")]),
        (&[], &[("ORBIT_TASK_ACTOR_KIND", "agent")]),
    ];
    for (extra, env) in refused {
        let mut args = vec!["task", "update", &id];
        args.extend_from_slice(&set);
        args.extend_from_slice(extra);
        assert_fenced(&fixture, &id, &args, env, &before);
    }
    let input = json!({"id": id, "hold": {"reason": "why", "until": "when"}}).to_string();
    assert_fenced(
        &fixture,
        &id,
        &["tool", "run", "orbit.task.update", "--input", &input],
        &[],
        &before,
    );

    let refused = fixture
        .command(&["tool", "run", "orbit.task.update", "--input", &input])
        .output()
        .unwrap();
    let refused = String::from_utf8_lossy(&refused.stderr);
    assert!(refused.contains("ask the operator"), "{refused}");

    if crate::confined_answer::defer_confined_answer(
        "claimed_operator_comment::an_operator_sets_and_releases_a_hold_alone_under_an_execution_claim",
    ) {
        return;
    }

    let mut args = vec!["task", "update", &id];
    args.extend_from_slice(&set);
    args.push("--json");
    fixture.json_as_operator(&args);
    let held = fixture.json(&["task", "show", &id, "--json"]);
    assert_eq!(held["hold"]["reason"], "Wait for the vendor", "{held}");
    assert_eq!(without_hold(held.clone()), without_hold(before.clone()));
    // An agent cannot release what the operator holds under the claim.
    assert_fenced(
        &fixture,
        &id,
        &["task", "update", &id, "--release-hold"],
        &[("ORBIT_AGENT_NAME", "claude")],
        &held,
    );
    fixture.json_as_operator(&["task", "update", &id, "--release-hold", "--json"]);
    let released = fixture.json(&["task", "show", &id, "--json"]);
    assert!(released["hold"].is_null(), "{released}");
    assert_eq!(without_hold(released), without_hold(before));
    assert_eq!(
        coordination(&runtime),
        journal,
        "a hold leaves the claim, its receipt and reservation untouched"
    );
}

/// Call `orbit.task.update` once over `orbit mcp serve --operator` and return
/// the server's answer.
fn update_over_operator_mcp(fixture: &Fixture, input: &Value) -> String {
    let requests = [
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "hold-test", "version": "0"}}}),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {
            "name": "orbit_task_update", "arguments": input}}),
    ]
    .map(|request| format!("{request}\n"))
    .concat();
    let served = fixture
        .command(&["mcp", "serve", "--operator"])
        .write_stdin(requests)
        .output()
        .unwrap();
    String::from_utf8(served.stdout)
        .unwrap()
        .lines()
        .find(|line| serde_json::from_str::<Value>(line).is_ok_and(|answer| answer["id"] == 2))
        .unwrap_or_else(|| panic!("{}", String::from_utf8_lossy(&served.stderr)))
        .to_string()
}

#[test]
fn a_claimed_hold_is_judged_by_the_recorded_hold_not_by_the_tag() {
    const NAME: &str =
        "claimed_operator_comment::a_claimed_hold_is_judged_by_the_recorded_hold_not_by_the_tag";
    if crate::isolated_test::run_in_child(NAME) {
        return;
    }
    if crate::confined_answer::defer_confined_answer(NAME) {
        return;
    }
    let fixture = Fixture::new();
    let shown = fixture.json(&["workspace", "show", "--format", "json"]);
    let runtime = orbit_core::runtime::with_actor(
        orbit_core::composition::from_roots(
            &fixture.root,
            Path::new(shown["orbit_root"].as_str().unwrap()),
        )
        .unwrap(),
        ActorIdentity::human("claim-fixture"),
    );
    for (phase, status) in [
        ("claimed", TaskStatus::InProgress),
        ("handed_off", TaskStatus::Review),
    ] {
        let id = task::add_task(
            &runtime,
            task::TaskAddParams {
                title: format!("Tagged and {phase}"),
                description: "A bare no-drain tag is no hold.".into(),
                plan: "Run under the claim.".into(),
                tags: vec!["late".into(), "no-drain".into()],
                status: Some(TaskStatus::Proposed),
                ..Default::default()
            },
        )
        .unwrap()
        .id
        .to_string();
        claim_with_phase(&runtime, &id, phase, status);
        let journal = coordination(&runtime);
        let show = || fixture.json(&["task", "show", &id, "--json"]);
        let refused_everywhere = |input: Value| {
            let before = show();
            assert_fenced(
                &fixture,
                &id,
                &[
                    "tool",
                    "run",
                    "orbit.task.update",
                    "--input",
                    &input.to_string(),
                ],
                &[("ORBIT_OPERATOR", "1")],
                &before,
            );
            let answer = update_over_operator_mcp(&fixture, &input);
            assert!(
                answer.contains(FENCE)
                    && answer.contains("recover the claim from the owner's operator console"),
                "{phase}: {answer}"
            );
            assert_eq!(
                show(),
                before,
                "{phase}: an operator's MCP session wrote nothing"
            );
        };

        // A bare tag is no hold: there is nothing to release.
        let bare = show();
        assert!(bare["hold"].is_null(), "{bare}");
        let release = ["task", "update", &id, "--release-hold"];
        let refused = fixture
            .command(&release)
            .env("ORBIT_OPERATOR", "1")
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&refused.stderr);
        assert!(
            !refused.status.success() && stderr.contains("no recorded hold"),
            "{phase}: {stderr}"
        );
        assert_eq!(show(), bare, "{phase}: the tag stays");
        refused_everywhere(json!({"id": id, "hold": {"reason": "why", "until": "when"}}));

        // The first hold on the tagged task, then a replacement.
        for reason in ["Wait for the vendor", "Wait for the second vendor"] {
            fixture.json_as_operator(&[
                "task",
                "update",
                &id,
                "--hold-reason",
                reason,
                "--hold-until",
                "It is confirmed",
                "--json",
            ]);
            let held = show();
            assert_eq!(held["hold"]["reason"], reason, "{phase}: {held}");
            assert_eq!(
                held["tags"], bare["tags"],
                "{phase}: the tags are unchanged"
            );
        }
        refused_everywhere(json!({"id": id, "hold": {}}));

        fixture.json_as_operator(&["task", "update", &id, "--release-hold", "--json"]);
        let released = show();
        assert!(released["hold"].is_null(), "{phase}: {released}");
        assert_eq!(released["tags"], json!(["late"]), "{phase}");
        assert_eq!(released["status"], bare["status"], "{phase}");
        assert_eq!(
            coordination(&runtime),
            journal,
            "{phase}: the claim is untouched"
        );
    }
}
