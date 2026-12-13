//! [ORB-15374] The owner's clock tick files one repair task per red base
//! failure: the first hold for a command and failure set files it, naming
//! the failures, the first red base and the held task, and every later hold
//! with the same failures, on another task or a later base, links to it.

use orbit_core::app::task;
use orbit_core::app::task::TaskAddParams;
use orbit_core::runtime::OrbitRuntime;
use orbit_engine::BaselineHoldStatus;
use orbit_engine::RunLifecycle;
use orbit_engine::baseline_red_hold_update;
use orbit_engine::review_gate::{ReplayBudget, verify_base_failure};
use orbit_types::task::TaskArtifact;
use orbit_types::task::TaskStatus;
use orbit_types::task::{
    ExternalRef, Task, TaskDecision, TaskHistoryEntry, TaskPriority, TaskRelationType,
};
use orbit_types::workflow::{
    BASELINE_RED_HOLD_EVENT, BASELINE_RED_HOLD_VERDICT_EVENT, BaselineHoldVerdict,
    BaselineRedFailures, BaselineRedHold,
};
use serde_json::Value;
use std::time::{Duration, Instant};

use super::review_baseline_hold::{git, held_on_red_base};
use super::review_gate_audit::Fixture;

/// The check `held_on_red_base` holds for; it prints `suite::broken` failing.
const CHECK: &str = "sh check.sh";

const REPAIR_REF_SYSTEM: &str = "baseline-red";

/// A check that passes on any tree.
const PASSING: &str = "#!/bin/sh\nexit 0\n";

fn tick(runtime: &OrbitRuntime) -> orbit_core::app::task::BaselineHoldRefresh {
    task::run_baseline_hold_tick(runtime.run(), Instant::now() + Duration::from_secs(60))
        .expect("the tick runs")
}

fn failing(tests: &[&str]) -> BaselineRedFailures {
    BaselineRedFailures::new(tests.iter().map(|test| format!("test {test}")), "")
}

/// A new task, held by run finalization's hold update for `hold`.
fn held_task(fixture: &Fixture, title: &str, hold: &BaselineRedHold) -> String {
    held_task_with(
        fixture,
        title,
        baseline_red_hold_update("task_pr_pipeline", hold),
    )
}

/// A new task, moved to the backlog by `update`.
fn held_task_with(
    fixture: &Fixture,
    title: &str,
    update: orbit_engine::TaskAutomationUpdate,
) -> String {
    let task = task::add_task(
        fixture.runtime.run(),
        TaskAddParams {
            title: title.into(),
            description: "A task whose delivery found the base red.".into(),
            acceptance_criteria: vec!["The change is delivered.".into()],
            ..Default::default()
        },
    )
    .unwrap();
    RunLifecycle::apply_task_automation_update(
        &orbit_core::test_support::EngineHost::new(fixture.runtime.run()),
        &task.id,
        update,
    )
    .unwrap();
    assert_eq!(
        task::get_task(fixture.runtime.stored(), &task.id)
            .unwrap()
            .status,
        TaskStatus::Backlog,
        "the task is held"
    );
    task.id
}

/// Every repair task the tick filed, oldest first.
fn repairs(fixture: &Fixture) -> Vec<Task> {
    let mut repairs = task::list_tasks_filtered(
        fixture.runtime.stored(),
        None,
        None,
        None,
        None,
        None,
        Some(REPAIR_REF_SYSTEM),
    )
    .unwrap();
    repairs.sort_by_key(|task| task.created_at);
    repairs
}

fn related(repair: &Task) -> Vec<String> {
    repair
        .relations
        .iter()
        .filter(|relation| relation.relation_type == TaskRelationType::RelatedTo)
        .map(|relation| relation.target.clone())
        .collect()
}

/// The reason of the latest verdict recorded on `task_id`'s hold.
fn latest_verdict(fixture: &Fixture, task_id: &str) -> String {
    let history = task::get_task_history(fixture.runtime.stored(), task_id).unwrap();
    let entry = history
        .iter()
        .rev()
        .find(|entry| entry.event == "baseline_red_hold_verdict")
        .unwrap_or_else(|| panic!("no verdict on {task_id}: {history:?}"));
    let verdict: Value = serde_json::from_str(entry.note.as_deref().unwrap()).unwrap();
    verdict["reason"].as_str().unwrap().to_string()
}

/// Commit a change on `main` that leaves the check red, returning the new tip.
fn move_base_still_red(fixture: &Fixture) -> String {
    git(&fixture.repo, &["checkout", "--quiet", "main"]);
    std::fs::write(fixture.repo.join("unrelated.txt"), "moved\n").unwrap();
    git(&fixture.repo, &["add", "unrelated.txt"]);
    git(
        &fixture.repo,
        &["commit", "--quiet", "-m", "move the base, still red"],
    );
    let tip = git(&fixture.repo, &["rev-parse", "HEAD"]);
    git(&fixture.repo, &["checkout", "--quiet", "candidate"]);
    tip
}

fn the_first_hold_files_one_repair_task_and_later_holds_link_to_it_across_tasks_and_bases() {
    // The fixture's own task is held by a hold written before holds kept
    // their failures: it has nothing to key a repair by.
    let (fixture, legacy) = held_on_red_base();
    assert!(legacy.failures.is_empty());
    let red = legacy.base_sha.clone();
    let hold = |run_id: &str, base_sha: &str, tests: &[&str]| BaselineRedHold {
        base_ref: "main".into(),
        base_sha: base_sha.into(),
        command: CHECK.into(),
        run_id: run_id.into(),
        selection: None,
        failures: failing(tests),
    };

    // The first hold naming `suite::broken` files the repair task.
    let first = held_task(
        &fixture,
        "First held task",
        &hold("jrun-red-1", &red, &["suite::broken"]),
    );
    let refresh = tick(&fixture.runtime);
    assert_eq!(refresh.repairs_filed.len(), 1, "{refresh:?}");
    let filed = repairs(&fixture);
    assert_eq!(filed.len(), 1, "one repair task: {filed:?}");
    let repair = &filed[0];
    assert_eq!(repair.id, refresh.repairs_filed[0]);
    assert_eq!(repair.status, TaskStatus::Backlog);
    assert_eq!(repair.priority, TaskPriority::High);
    assert!(
        repair.title.contains("`suite::broken`"),
        "the title names the test: {}",
        repair.title
    );
    for named in ["`test suite::broken`", CHECK, red.as_str(), first.as_str()] {
        assert!(
            repair.description.contains(named),
            "the repair task names {named}: {}",
            repair.description
        );
    }
    assert_eq!(related(repair), vec![first.clone()]);
    assert!(
        !related(repair).contains(&fixture.task_id),
        "a hold without failures files and links nothing"
    );
    assert!(
        latest_verdict(&fixture, &first).contains("failing: `suite::broken`"),
        "the hold's verdict names the failing test: {}",
        latest_verdict(&fixture, &first)
    );

    // A second task held for the same failure links to it; nothing is filed.
    let second = held_task(
        &fixture,
        "Second held task",
        &hold("jrun-red-2", &red, &["suite::broken"]),
    );
    let refresh = tick(&fixture.runtime);
    assert!(refresh.repairs_filed.is_empty(), "{refresh:?}");
    assert_eq!(refresh.repairs_linked, vec![second.clone()], "{refresh:?}");
    let filed = repairs(&fixture);
    assert_eq!(filed.len(), 1, "{filed:?}");
    assert_eq!(related(&filed[0]), vec![first.clone(), second.clone()]);
    let comments = task::get_task_comments(fixture.runtime.stored(), &filed[0].id).unwrap();
    assert!(
        comments
            .iter()
            .any(|comment| comment.message.contains(&second)),
        "the repair task comments the newly held task: {comments:?}"
    );

    // A tick with nothing new changes nothing.
    let refresh = tick(&fixture.runtime);
    assert!(
        refresh.repairs_filed.is_empty() && refresh.repairs_linked.is_empty(),
        "{refresh:?}"
    );
    assert_eq!(repairs(&fixture).len(), 1);

    // The base moves and stays red the same way: a task held on the new tip
    // links to the same repair task, which still names the first red base.
    let moved = move_base_still_red(&fixture);
    task::refresh_baseline_holds(fixture.runtime.run(), None).unwrap();
    assert!(
        latest_verdict(&fixture, &first).contains(&format!(
            "moved to {moved}, where required validation `{CHECK}` still fails; failing: \
             `suite::broken`"
        )),
        "the moved base's verdict names what still fails: {}",
        latest_verdict(&fixture, &first)
    );
    let third = held_task(
        &fixture,
        "Third held task",
        &hold("jrun-red-3", &moved, &["suite::broken"]),
    );
    let refresh = tick(&fixture.runtime);
    assert!(refresh.repairs_filed.is_empty(), "{refresh:?}");
    assert_eq!(refresh.repairs_linked, vec![third.clone()], "{refresh:?}");
    let filed = repairs(&fixture);
    assert_eq!(filed.len(), 1, "{filed:?}");
    assert_eq!(related(&filed[0]), vec![first, second, third]);
    assert!(filed[0].description.contains(&red));

    // Another failure set on the same command is another repair.
    let other = held_task(
        &fixture,
        "Fourth held task",
        &hold("jrun-red-4", &moved, &["suite::broken", "suite::other"]),
    );
    let refresh = tick(&fixture.runtime);
    assert_eq!(refresh.repairs_filed.len(), 1, "{refresh:?}");
    let filed = repairs(&fixture);
    assert_eq!(filed.len(), 2, "{filed:?}");
    assert_eq!(related(&filed[1]), vec![other]);
}

fn a_command_that_names_no_test_files_one_repair_from_its_output_tail() {
    let (fixture, legacy) = held_on_red_base();
    let output = "checking README.md\nREADME.md: lint is red\nmake: *** [Makefile:3: ci-lint] \
                  Error 2\n";
    let hold = BaselineRedHold {
        base_ref: "main".into(),
        base_sha: legacy.base_sha.clone(),
        command: "make ci-lint".into(),
        run_id: "jrun-lint-1".into(),
        selection: None,
        failures: BaselineRedFailures::new(Vec::new(), output),
    };
    assert!(hold.failures.identities.is_empty());

    let first = held_task(&fixture, "First lint-held task", &hold);
    let refresh = tick(&fixture.runtime);
    assert_eq!(refresh.repairs_filed.len(), 1, "{refresh:?}");
    let second = held_task(
        &fixture,
        "Second lint-held task",
        &BaselineRedHold {
            run_id: "jrun-lint-2".into(),
            ..hold.clone()
        },
    );
    let refresh = tick(&fixture.runtime);
    assert_eq!(refresh.repairs_linked, vec![second.clone()], "{refresh:?}");

    let filed = repairs(&fixture);
    assert_eq!(filed.len(), 1, "{filed:?}");
    let repair = &filed[0];
    assert!(
        repair.title.contains("`make ci-lint`"),
        "with no test to name, the title names the command: {}",
        repair.title
    );
    assert!(
        repair.description.contains("README.md: lint is red"),
        "the repair task quotes the base output's tail: {}",
        repair.description
    );
    assert_eq!(related(repair), vec![first.clone(), second]);
    assert!(
        latest_verdict(&fixture, &first).contains("`README.md: lint is red`"),
        "the verdict names the output's tail: {}",
        latest_verdict(&fixture, &first)
    );
}

/// Reproduced identity-less failures key repairs on command and normalized
/// diagnostics, so host paths and output tails cannot create duplicate repairs.
fn diagnostic_fingerprints_file_one_repair_and_link_later_holds() {
    let fixture = super::review_baseline_hold::fixture(
        "#!/bin/sh\necho 'policy denied widget'\nprintf '%s/src/lib.rs\\n' \"$PWD\"\nexit 2\n",
        "after\n",
    );
    let base_sha = git(&fixture.repo, &["rev-parse", "main"]);
    let make_hold = |command: &str| {
        let check = verify_base_failure(
            &orbit_core::test_support::EngineHost::new(fixture.runtime.run()),
            &fixture.repo,
            &base_sha,
            command,
            &[],
            "jrun-diagnostic",
            ReplayBudget::new(Duration::from_secs(60)),
        )
        .unwrap();
        let failures = check.base_failures();
        assert_eq!(failures.identities.len(), 1, "{:?}", check.verdict);
        assert!(failures.identities[0].starts_with("diagnostic fingerprint sha256:"));
        assert!(failures.identity_digest.is_some());
        BaselineRedHold {
            base_ref: "main".into(),
            base_sha: base_sha.clone(),
            command: command.into(),
            run_id: "jrun-diagnostic".into(),
            selection: None,
            failures,
        }
    };
    let hold = make_hold(CHECK);
    let first = held_task(&fixture, "First diagnostic-held task", &hold);
    assert_eq!(tick(&fixture.runtime).repairs_filed.len(), 1);
    let mut later = make_hold(CHECK);
    later.failures.tail = vec!["a different per-run output tail".into()];
    let second = held_task(&fixture, "Second diagnostic-held task", &later);
    let refresh = tick(&fixture.runtime);
    assert!(refresh.repairs_filed.is_empty(), "{refresh:?}");
    assert_eq!(refresh.repairs_linked, vec![second.clone()]);
    let filed = repairs(&fixture);
    assert_eq!(filed.len(), 1);
    assert_eq!(related(&filed[0]), vec![first, second]);
    assert!(
        hold.failures
            .tail
            .iter()
            .any(|line| line.contains("policy denied widget")),
        "the fingerprinted hold keeps the output tail: {:?}",
        hold.failures
    );
    assert!(
        filed[0].description.contains("policy denied widget")
            && filed[0].description.contains(&hold.failures.identities[0]),
        "the repair names the fingerprint and quotes the readable tail: {}",
        filed[0].description
    );

    let other_command = make_hold("sh ./check.sh");
    assert_eq!(other_command.failures.identities, hold.failures.identities);
    held_task(&fixture, "Another command", &other_command);
    assert_eq!(tick(&fixture.runtime).repairs_filed.len(), 1);
    assert_eq!(
        repairs(&fixture).len(),
        2,
        "command is part of the repair key"
    );
}

/// Attach `path` to `task_id` as the base run's log would be.
fn attach(fixture: &Fixture, task_id: &str, path: &str, content: &str) {
    task::update_task_with_identity(
        fixture.runtime.run(),
        task_id,
        task::TaskUpdateParams {
            upsert_artifacts: vec![TaskArtifact::from_text(path, content)],
            ..Default::default()
        },
        None,
        Some("codex".into()),
    )
    .unwrap();
}

fn artifact_paths(fixture: &Fixture, task_id: &str) -> Vec<String> {
    let mut paths = task::get_task_artifact_manifest(fixture.runtime.stored(), task_id)
        .unwrap()
        .into_iter()
        .map(|file| file.path)
        .collect::<Vec<_>>();
    paths.sort();
    paths
}

/// The repair task carries the held task's base run log for its hold's run,
/// and is filed without one when the held task has none [F2026-12-223].
fn the_repair_task_copies_the_held_tasks_baseline_log_when_present() {
    let (fixture, legacy) = held_on_red_base();
    let hold = |run_id: &str, tests: &[&str]| BaselineRedHold {
        base_ref: "main".into(),
        base_sha: legacy.base_sha.clone(),
        command: CHECK.into(),
        run_id: run_id.into(),
        selection: None,
        failures: failing(tests),
    };

    let with_log = held_task(
        &fixture,
        "Held with a base log",
        &hold("jrun-log-1", &["suite::one"]),
    );
    attach(
        &fixture,
        &with_log,
        "validation/jrun-log-1/0.baseline.json",
        r#"{"output":"base output"}"#,
    );
    attach(&fixture, &with_log, "validation/jrun-log-1/0.json", "{}");
    attach(
        &fixture,
        &with_log,
        "validation/jrun-other/0.baseline.json",
        "{}",
    );
    let without_log = held_task(
        &fixture,
        "Held without a base log",
        &hold("jrun-log-2", &["suite::two"]),
    );

    let refresh = tick(&fixture.runtime);
    assert_eq!(refresh.repairs_filed.len(), 2, "{refresh:?}");
    let filed = repairs(&fixture);
    let repair_for = |held: &str| {
        filed
            .iter()
            .find(|repair| related(repair) == vec![held.to_string()])
            .unwrap_or_else(|| panic!("no repair for {held}: {filed:?}"))
    };

    let copied = repair_for(&with_log);
    assert_eq!(
        artifact_paths(&fixture, &copied.id),
        vec!["validation/jrun-log-1/0.baseline.json".to_string()],
        "only this run's base log is copied"
    );
    let artifact = task::get_task_artifact(
        fixture.runtime.stored(),
        &copied.id,
        "validation/jrun-log-1/0.baseline.json",
    )
    .unwrap()
    .expect("the copied log is readable");
    assert_eq!(artifact.content, br#"{"output":"base output"}"#);

    let bare = repair_for(&without_log);
    assert!(
        artifact_paths(&fixture, &bare.id).is_empty(),
        "no base log, nothing to copy, and the repair is still filed"
    );
}

/// [ORB-35648] A claimed run's base log sits under its claim namespace,
/// `validation/<claim_id>/<n>.baseline.json`, and names its run in its JSON.
/// The repair task copies that log for its own run, and no other log.
fn the_repair_task_copies_a_claimed_runs_baseline_log_by_its_recorded_run_id() {
    let (fixture, legacy) = held_on_red_base();
    let hold = |run_id: &str, tests: &[&str]| BaselineRedHold {
        base_ref: "main".into(),
        base_sha: legacy.base_sha.clone(),
        command: CHECK.into(),
        run_id: run_id.into(),
        selection: None,
        failures: failing(tests),
    };
    let claimed_log =
        r#"{"role":"baseline","run_id":"jrun-claimed-1","output":"claimed base output"}"#;

    let claimed = held_task(
        &fixture,
        "Held by a claimed run",
        &hold("jrun-claimed-1", &["suite::claimed"]),
    );
    attach(
        &fixture,
        &claimed,
        "validation/claim-1/0.baseline.json",
        claimed_log,
    );
    // Another run's base log, other kinds of log and an unreadable log stay put.
    attach(
        &fixture,
        &claimed,
        "validation/claim-1/1.baseline.json",
        r#"{"role":"baseline","run_id":"jrun-claimed-other"}"#,
    );
    attach(
        &fixture,
        &claimed,
        "validation/claim-1/2.failed.json",
        r#"{"role":"candidate","run_id":"jrun-claimed-1"}"#,
    );
    attach(
        &fixture,
        &claimed,
        "validation/claim-1/3.json",
        r#"{"run_id":"jrun-claimed-1"}"#,
    );
    attach(
        &fixture,
        &claimed,
        "validation/claim-1/4.baseline.json",
        "not json",
    );
    // A different claim's log for another run stays out too.
    attach(
        &fixture,
        &claimed,
        "validation/claim-9/0.baseline.json",
        r#"{"role":"baseline","run_id":"jrun-claimed-9"}"#,
    );

    // A claim's log that records another run is not this hold's log, even
    // under the same claim namespace.
    let other_run = held_task(
        &fixture,
        "Held by another claimed run",
        &hold("jrun-claimed-2", &["suite::other"]),
    );
    attach(
        &fixture,
        &other_run,
        "validation/claim-1/0.baseline.json",
        r#"{"role":"baseline","run_id":"jrun-claimed-1"}"#,
    );

    let refresh = tick(&fixture.runtime);
    assert_eq!(refresh.repairs_filed.len(), 2, "{refresh:?}");
    let filed = repairs(&fixture);
    let repair_for = |held: &str| {
        filed
            .iter()
            .find(|repair| related(repair) == vec![held.to_string()])
            .unwrap_or_else(|| panic!("no repair for {held}: {filed:?}"))
    };

    let copied = repair_for(&claimed);
    assert_eq!(
        artifact_paths(&fixture, &copied.id),
        vec!["validation/claim-1/0.baseline.json".to_string()],
        "only this run's claimed base log is copied"
    );
    let artifact = task::get_task_artifact(
        fixture.runtime.stored(),
        &copied.id,
        "validation/claim-1/0.baseline.json",
    )
    .unwrap()
    .expect("the copied log is readable");
    assert_eq!(artifact.content, claimed_log.as_bytes());

    let bare = repair_for(&other_run);
    assert!(
        artifact_paths(&fixture, &bare.id).is_empty(),
        "another run's log under the claim namespace is not copied"
    );
}

fn complete_failure_sets_key_repairs_before_display_truncation() {
    let (fixture, legacy) = held_on_red_base();
    let common = (0..20)
        .map(|i| format!("test runtime suite::a_{i:02}"))
        .collect::<Vec<_>>();
    let mut left = common.clone();
    left.push("test runtime suite::z_left".into());
    let mut right = common;
    right.push("test runtime suite::z_right".into());
    // Both records have 20 entries and one omitted identity. The long-name
    // pair instead differs beyond a UTF-8 display cut in its only entry.
    let prefix = format!("test suite::long_{}", "é".repeat(130));
    let cases = [
        (left.clone(), right),
        (
            vec![format!("{prefix}left")],
            vec![format!("{prefix}right")],
        ),
    ];
    let hold = |identities: Vec<String>| BaselineRedHold {
        base_ref: "main".into(),
        base_sha: legacy.base_sha.clone(),
        command: CHECK.into(),
        run_id: "jrun-truncated".into(),
        selection: None,
        failures: BaselineRedFailures::new(identities, ""),
    };
    let left_hold = hold(left.clone());
    let mut first = String::new();
    for (i, (left, right)) in cases.into_iter().enumerate() {
        let left = hold(left);
        let right = hold(right);
        assert_eq!(left.failures.identities, right.failures.identities);
        assert_eq!(left.failures.omitted, right.failures.omitted);
        assert_eq!(left.failures.tail, right.failures.tail);
        assert_eq!(left.failures.describe(), right.failures.describe());
        assert_ne!(
            left.failures.identity_digest,
            right.failures.identity_digest
        );
        for failures in [&left.failures, &right.failures] {
            assert!(failures.identities.len() <= 20);
            assert!(failures.identities.iter().all(|name| name.len() <= 243));
            assert!(serde_json::to_vec(failures).unwrap().len() < 6000);
        }
        let left_id = held_task(&fixture, &format!("Left collision case {i}"), &left);
        let right_id = held_task(&fixture, &format!("Right collision case {i}"), &right);
        if i == 0 {
            first = left_id.clone();
        }
        let refresh = tick(&fixture.runtime);
        assert_eq!(refresh.repairs_filed.len(), 2, "{refresh:?}");
        let filed = repairs(&fixture);
        assert_eq!(filed.len(), (i + 1) * 2, "{filed:?}");
        for held_id in [left_id, right_id] {
            assert_eq!(
                filed
                    .iter()
                    .filter(|repair| related(repair) == vec![held_id.clone()])
                    .count(),
                1,
                "each complete set gets its own repair: {filed:?}"
            );
        }
    }
    let filed = repairs(&fixture);
    let keys = filed
        .iter()
        .flat_map(|repair| repair.external_refs.iter())
        .map(|reference| (&reference.system, &reference.id))
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(keys.len(), 4, "the exact repair references are distinct");

    // Reordering, whitespace, duplicate names and the bare libtest echo of
    // a qualified nextest name leave the complete normalized set unchanged.
    let reordered = left
        .iter()
        .rev()
        .map(|name| format!("  {name}  "))
        .chain([left[0].clone(), "test suite::z_left".into(), " ".into()])
        .collect();
    let second_hold = hold(reordered);
    assert_eq!(second_hold.failures, left_hold.failures);
    let second = held_task(&fixture, "Reordered held task", &second_hold);
    let refresh = tick(&fixture.runtime);
    assert!(refresh.repairs_filed.is_empty(), "{refresh:?}");
    assert_eq!(refresh.repairs_linked, vec![second.clone()], "{refresh:?}");

    let moved = move_base_still_red(&fixture);
    task::refresh_baseline_holds(fixture.runtime.run(), None).unwrap();
    let third = held_task(
        &fixture,
        "Same complete set on a new base",
        &BaselineRedHold {
            base_sha: moved,
            run_id: "jrun-truncated-later".into(),
            ..left_hold
        },
    );
    let refresh = tick(&fixture.runtime);
    assert!(refresh.repairs_filed.is_empty(), "{refresh:?}");
    assert_eq!(refresh.repairs_linked, vec![third.clone()], "{refresh:?}");
    let filed = repairs(&fixture);
    assert_eq!(filed.len(), 4);
    let repair = filed
        .iter()
        .find(|repair| related(repair).contains(&first))
        .unwrap();
    assert_eq!(related(repair), vec![first, second, third]);
}

fn persisted_holds_without_a_digest_find_their_existing_repair() {
    let (fixture, legacy) = held_on_red_base();
    // A persisted hold from before the digest field existed, rather than a
    // new constructor whose identity could change alongside the key code.
    let text = format!(
        "[baseline_red] {} old hold",
        serde_json::json!({
            "base_ref": "main", "base_sha": legacy.base_sha, "command": CHECK,
            "run_id": "jrun-legacy", "failures": {"identities": ["test suite::legacy"]}
        })
    );
    let hold = BaselineRedHold::from_text(&text).expect("older holds stay readable");
    assert!(hold.failures.identity_digest.is_none());
    // Frozen pre-digest key for (sh check.sh, test suite::legacy, 0, empty tail).
    let repair = task::add_task(
        fixture.runtime.run(),
        TaskAddParams {
            title: "Existing legacy repair".into(),
            description: "An open repair filed before failure digests.".into(),
            acceptance_criteria: vec!["The check passes.".into()],
            status: Some(TaskStatus::Backlog),
            external_refs: vec![
                ExternalRef::try_new(
                    REPAIR_REF_SYSTEM.into(),
                    "20b0aef7dc300e9deecff765".into(),
                    None,
                )
                .unwrap(),
            ],
            ..Default::default()
        },
    )
    .unwrap();
    let first = held_task(&fixture, "Legacy held task", &hold);
    let second = held_task(
        &fixture,
        "Another legacy held task",
        &BaselineRedHold {
            run_id: "jrun-legacy-later".into(),
            ..hold
        },
    );
    let refresh = tick(&fixture.runtime);
    assert!(refresh.repairs_filed.is_empty(), "{refresh:?}");
    let filed = repairs(&fixture);
    assert_eq!(filed.len(), 1, "legacy repair is reused: {filed:?}");
    assert_eq!(filed[0].id, repair.id);
    let related = related(&filed[0])
        .into_iter()
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(related, [first, second].into_iter().collect());
}

/// [ORB-15412] A standing hold whose base already has a cached passing
/// result lifts on the tick without filing a repair for the failure the base
/// has since resolved.
fn a_cached_green_base_lifts_a_hold_without_filing_its_repair() {
    let (fixture, legacy) = held_on_red_base();
    let hold = BaselineRedHold {
        base_ref: "main".into(),
        base_sha: legacy.base_sha.clone(),
        command: CHECK.into(),
        run_id: "jrun-green-1".into(),
        selection: None,
        failures: failing(&["suite::broken"]),
    };
    let held = held_task(&fixture, "Held task whose base turns green", &hold);

    // `main` fixes the failure, and the real status path judges the new tip
    // and records that passing result in the base-result cache.
    git(&fixture.repo, &["checkout", "--quiet", "main"]);
    std::fs::write(fixture.repo.join("check.sh"), PASSING).unwrap();
    git(
        &fixture.repo,
        &["commit", "--quiet", "-am", "base fixes the failure"],
    );
    git(&fixture.repo, &["checkout", "--quiet", "candidate"]);
    assert!(
        matches!(
            orbit_engine::baseline_hold_status(
                &orbit_core::test_support::EngineHost::new(fixture.runtime.run()),
                &fixture.repo,
                &hold
            ),
            BaselineHoldStatus::Lifted(_)
        ),
        "the passing tip lifts the hold"
    );

    let refresh = tick(&fixture.runtime);
    assert!(refresh.lifted.contains(&held), "{refresh:?}");
    assert!(
        refresh.repairs_filed.is_empty() && refresh.repairs_linked.is_empty(),
        "{refresh:?}"
    );
    let filed = repairs(&fixture);
    assert!(
        filed.is_empty(),
        "no repair for a resolved failure: {filed:?}"
    );
}

/// [ORB-22991] A hold records itself as a typed decision beside its
/// unchanged note, and each verdict likewise; holds and verdicts written
/// before typed decisions, as note text alone, still hold and lift.
fn holds_and_verdicts_written_as_notes_alone_still_hold_and_lift() {
    let (fixture, legacy) = held_on_red_base();
    let hold = |run_id: &str| BaselineRedHold {
        run_id: run_id.into(),
        failures: failing(&["suite::broken"]),
        ..legacy.clone()
    };
    let typed_update = baseline_red_hold_update("task_pr_pipeline", &hold("jrun-typed"));
    let typed_note = typed_update.status_note.clone();
    let typed = held_task_with(&fixture, "Typed hold", typed_update);
    let hold_entry = |task_id: &str| {
        task::get_task_history(fixture.runtime.stored(), task_id)
            .unwrap()
            .into_iter()
            .rev()
            .find(|entry| entry.event == BASELINE_RED_HOLD_EVENT)
            .unwrap()
    };
    let entry = hold_entry(&typed);
    assert_eq!(
        entry.decision,
        Some(TaskDecision::BaselineRedHold(hold("jrun-typed"))),
        "a new hold carries its typed decision"
    );
    assert_eq!(entry.note, typed_note, "beside the note it always wrote");
    assert_eq!(
        entry.note.as_deref().and_then(BaselineRedHold::from_text),
        Some(hold("jrun-typed")),
        "older readers still find the hold in the note"
    );

    // Entries in the shape written before typed decisions: note text only.
    let note_only = |run_id: &str| orbit_engine::TaskAutomationUpdate {
        status_decision: None,
        ..baseline_red_hold_update("task_pr_pipeline", &hold(run_id))
    };
    let note_held = held_task_with(&fixture, "Note-only hold", note_only("jrun-note"));
    assert_eq!(hold_entry(&note_held).decision, None);
    let note_lifted = held_task_with(&fixture, "Note-only lifted hold", note_only("jrun-lifted"));
    RunLifecycle::apply_task_automation_update(
        &orbit_core::test_support::EngineHost::new(fixture.runtime.run()),
        &note_lifted,
        orbit_engine::TaskAutomationUpdate {
            append_history: vec![TaskHistoryEntry {
                actor: None,
                at: chrono::Utc::now(),
                by: "system".into(),
                event: BASELINE_RED_HOLD_VERDICT_EVENT.into(),
                note: Some(r#"{"lifted":true,"reason":"the base passes"}"#.into()),
                from_status: None,
                to_status: None,
                operation_id: None,
                decision: None,
                surface: None,
                caller: None,
            }],
            ..Default::default()
        },
    )
    .unwrap();

    let refresh = task::refresh_baseline_holds(fixture.runtime.run(), None).unwrap();
    for task_id in [&typed, &note_held] {
        assert!(
            refresh.held.contains(task_id),
            "{task_id} held: {refresh:?}"
        );
    }
    assert!(
        !refresh.held.contains(&note_lifted) && !refresh.lifted.contains(&note_lifted),
        "a note-only lifting verdict is read: {refresh:?}"
    );
    let verdict = task::get_task_history(fixture.runtime.stored(), &note_held)
        .unwrap()
        .into_iter()
        .rev()
        .find(|entry| entry.event == BASELINE_RED_HOLD_VERDICT_EVENT)
        .unwrap();
    let Some(TaskDecision::BaselineHoldVerdict(recorded)) = verdict.decision.clone() else {
        panic!("a new verdict carries its typed decision: {verdict:?}");
    };
    assert!(!recorded.lifted);
    assert_eq!(
        verdict
            .note
            .as_deref()
            .map(serde_json::from_str::<BaselineHoldVerdict>)
            .and_then(Result::ok),
        Some(recorded),
        "the verdict note keeps the serialized verdict older readers parse"
    );
}

// Related boundary scenarios share the isolated table fixture.
crate::scenario_table!(
    the_first_hold_files_one_repair_task_and_later_holds_link_to_it_across_tasks_and_bases_scenarios,
    the_first_hold_files_one_repair_task_and_later_holds_link_to_it_across_tasks_and_bases,
    a_command_that_names_no_test_files_one_repair_from_its_output_tail,
    diagnostic_fingerprints_file_one_repair_and_link_later_holds,
    the_repair_task_copies_the_held_tasks_baseline_log_when_present,
    the_repair_task_copies_a_claimed_runs_baseline_log_by_its_recorded_run_id,
    complete_failure_sets_key_repairs_before_display_truncation,
    persisted_holds_without_a_digest_find_their_existing_repair,
    a_cached_green_base_lifts_a_hold_without_filing_its_repair,
    holds_and_verdicts_written_as_notes_alone_still_hold_and_lift
);
