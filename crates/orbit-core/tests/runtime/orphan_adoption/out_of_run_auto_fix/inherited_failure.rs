//! [ORB-36562] An `--auto-fix` drain pass revisits a stopped delivery's pull
//! request whose head failed as its base did, once the base turns green: a
//! clean head missing the tip is refreshed once. A head containing the tip
//! goes to the repair ledger. A conflicting pull request behind a held
//! successor is repaired through the newest delivery that opened it. A red
//! base waits without spending a repair; an unrelated failure, a changed
//! head, a stopped drain and an opted-out task keep their ordinary handling.

use orbit_core::runtime::task_pr_forge::{BaseBranchChecks, BaseCommitChecks};
use orbit_engine::CheckState;
use orbit_types::workflow::{
    CI_BASE_SUSPECT_EVENT, PR_AUTO_FIX_BASE_RED_EVENT, PullRequestRefreshOutcome,
};

use super::*;

const SHARD: &str = "Test shard 1/3";

const CLIPPY: &str = "Check / Clippy / Test";

/// A base commit and how its required checks ended.
type BaseCommit<'a> = (&'a str, Option<CheckState>);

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

/// The base's tip is not green, and its newest commits, tip first, ended as
/// `commits` say.
fn moving_base(fx: &Fixture, commits: &[BaseCommit<'_>]) {
    base(fx, commits[0].0, false);
    fx.forge.0.lock().unwrap().base_history = Some(
        commits
            .iter()
            .map(|(sha, state)| BaseCommitChecks {
                sha: (*sha).to_string(),
                state: *state,
            })
            .collect(),
    );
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
    assert_eq!(started["blocker"], "failed_checks");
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

/// Commits land faster than their checks finish, so the tip is always running:
/// the newest finished commit decides, and only when it contains `base-0`, the
/// commit recorded red.
#[test]
fn a_green_commit_behind_a_running_tip_ends_the_wait() {
    const RUNNING: Option<CheckState> = Some(CheckState::Pending);
    const GREEN: Option<CheckState> = Some(CheckState::Passed);
    const RED: Option<CheckState> = Some(CheckState::Failed);
    let fx = fixture();
    let drain = fx.drain();
    let leaf = fx.stopped_leaf(152, "review", Shelf::Review);
    fx.blocked(&leaf, PUBLISHED, BOT, false, &[SHARD]);
    record_inherited(&fx, &leaf, PUBLISHED, true);

    let keeps_waiting: [(&str, &[BaseCommit<'_>], &str); 5] = [
        (
            "a newer finished run is red",
            &[
                ("tip", RUNNING),
                ("red", RED),
                ("green", GREEN),
                ("base-0", RED),
            ],
            "still red at red",
        ),
        (
            "the green commit is older than the recorded red",
            &[("tip", RUNNING), ("base-0", RUNNING), ("green", GREEN)],
            "not known to contain base-0",
        ),
        (
            "a newer commit cannot be read",
            &[
                ("tip", RUNNING),
                ("odd", None),
                ("green", GREEN),
                ("base-0", RED),
            ],
            "checks of odd cannot be read",
        ),
        (
            "nothing finished",
            &[("tip", RUNNING), ("base-0", RUNNING)],
            "no recent commit finished",
        ),
        (
            "the tip itself is red",
            &[("tip", RED), ("green", GREEN)],
            "still red at tip",
        ),
    ];
    for (case, commits, why) in keeps_waiting {
        moving_base(&fx, commits);
        let pass = fx.pass(&drain, "review", true);
        assert_skip_with(&pass, &leaf.task, "base_red", &[why, "spends no repair"]);
        assert!(refreshes(&fx).is_empty(), "{case}: {pass}");
    }

    moving_base(
        &fx,
        &[
            ("tip", RUNNING),
            ("green", GREEN),
            ("red", RED),
            ("base-0", RED),
        ],
    );
    let pass = fx.pass(&drain, "review", true);
    let started = started_of(&pass, &leaf.task);
    assert_eq!(started["action"], "inherited_refresh", "{pass}");
    assert_eq!(started["base_sha"], "tip", "{pass}");
    assert_eq!(started["green_base_sha"], "green", "{pass}");
    assert_eq!(refreshes(&fx).len(), 1, "{pass}");
    fx.assert_not_resumed(&leaf);

    // The refresh proves no merge: the new head owes its required checks.
    let state = fx.forge.0.lock().unwrap();
    let blockers = &state.blockers[&152];
    assert_eq!(blockers.head_sha, format!("{PUBLISHED}-refreshed"));
    assert_eq!(blockers.pending_required_checks, [SHARD]);
    drop(state);
    let pass = fx.pass(&drain, "review", true);
    assert_not_started(&pass, &leaf.task);
}

#[test]
fn skipped_or_neutral_tip_waits_for_the_newest_finished_ancestor() {
    for conclusion in ["SKIPPED", "NEUTRAL"] {
        let fx = fixture();
        let drain = fx.drain();
        let leaf = fx.stopped_leaf(153, "review", Shelf::Review);
        fx.blocked(&leaf, PUBLISHED, BOT, false, &[SHARD]);
        record_inherited(&fx, &leaf, PUBLISHED, true);

        // The forge classifies both conclusions as pending and the tip as not green.
        moving_base(
            &fx,
            &[
                ("tip", Some(CheckState::Pending)),
                ("base-0", Some(CheckState::Failed)),
            ],
        );
        let pass = fx.pass(&drain, "review", true);
        assert_skip_with(&pass, &leaf.task, "base_red", &["still red at base-0"]);
        assert!(refreshes(&fx).is_empty(), "{conclusion}: {pass}");

        moving_base(
            &fx,
            &[
                ("tip", Some(CheckState::Pending)),
                ("green", Some(CheckState::Passed)),
                ("base-0", Some(CheckState::Failed)),
            ],
        );
        let pass = fx.pass(&drain, "review", true);
        let started = started_of(&pass, &leaf.task);
        assert_eq!(started["base_sha"], "tip", "{conclusion}: {pass}");
        assert_eq!(started["green_base_sha"], "green", "{conclusion}: {pass}");
        assert_eq!(refreshes(&fx).len(), 1);
    }
}

fn base_commits(fx: &Fixture) -> (impl Fn(&[&str]) -> String, String, String) {
    let repo = fx.runtime.base().paths().repo_root.clone();
    let git = move |args: &[&str]| {
        let output = std::process::Command::new("git")
            .current_dir(&repo)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    };
    git(&["init", "--quiet"]);
    let tree = git(&["write-tree"]);
    let red = git(&["commit-tree", &tree, "-m", "red"]);
    let green = git(&["commit-tree", &tree, "-p", &red, "-m", "green"]);
    (git, red, green)
}

/// A recorded red commit older than the commits the forge lists is found in
/// the local checkout; one the checkout does not know keeps the wait.
#[test]
fn a_recorded_red_commit_behind_the_listed_history_is_found_in_the_checkout() {
    let fx = fixture();
    let drain = fx.drain();
    let (git, red, green) = base_commits(&fx);
    let tree = git(&["write-tree"]);
    let unrelated = git(&["commit-tree", &tree, "-m", "unrelated"]);
    let leaf = fx.stopped_leaf(153, "review", Shelf::Review);
    fx.blocked(&leaf, PUBLISHED, BOT, false, &[SHARD]);
    append_history(
        &fx.runtime,
        &leaf.task,
        vec![history_entry(
            PR_AUTO_FIX_BASE_RED_EVENT,
            json!({"failed_head": PUBLISHED, "reason": "base_red", "red_base": red,
                "landed_base": "tip-then"})
            .to_string(),
        )],
    );

    let listed = |oldest: &str| {
        moving_base(
            &fx,
            &[
                ("tip", Some(CheckState::Pending)),
                (oldest, Some(CheckState::Passed)),
            ],
        );
    };
    listed(&unrelated);
    let pass = fx.pass(&drain, "review", true);
    assert_skip_with(
        &pass,
        &leaf.task,
        "base_red",
        &["not known to contain", &red],
    );
    assert!(refreshes(&fx).is_empty(), "{pass}");
    listed(&green);
    let pass = fx.pass(&drain, "review", true);
    assert_eq!(
        started_of(&pass, &leaf.task)["green_base_sha"],
        green.as_str()
    );
}

#[test]
fn a_head_is_refreshed_at_most_once_per_base_tip() {
    let fx = fixture();
    let drain = fx.drain();
    let leaf = fx.stopped_leaf(142, "review", Shelf::Review);
    fx.blocked(&leaf, PUBLISHED, BOT, false, &[SHARD]);
    record_inherited(&fx, &leaf, PUBLISHED, false);
    fx.forge.0.lock().unwrap().refresh_outcome = Some(PullRequestRefreshOutcome::Refused {
        reason: "branch protection".into(),
    });
    base(&fx, "base-1", true);

    let ready = fx.fix_pr_readiness(&leaf.task, false);
    assert_eq!(ready["available"], true, "{ready}");
    assert_eq!(ready["blocker"], "failed_checks", "{ready}");
    let pass = fx.pass(&drain, "review", true);
    assert_skip_with(&pass, &leaf.task, "refresh_refused", &["branch protection"]);
    let pass = fx.pass(&drain, "review", true);
    assert_skip(&pass, &leaf.task, "already_refreshed");
    let ready = fx.fix_pr_readiness(&leaf.task, false);
    assert_eq!(ready["reason"], "already_refreshed", "{ready}");
    assert_eq!(
        refusal_of(&leaf.task, fx.dashboard_start(&leaf.task, false)).reason(),
        "already_refreshed"
    );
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

#[test]
fn a_head_containing_the_green_tip_spends_a_repair_instead_of_refreshing() {
    let fx = fixture();
    let (git, _, green) = base_commits(&fx);
    let tree = git(&["write-tree"]);
    let head = git(&["commit-tree", &tree, "-p", &green, "-m", "head"]);
    let leaf = fx.stopped_leaf(154, "review", Shelf::Review);
    fx.blocked(&leaf, &head, BOT, false, &[SHARD]);
    record_inherited(&fx, &leaf, &head, false);
    base(&fx, &green, true);
    let ready = fx.fix_pr_readiness(&leaf.task, false);
    let started = fx.dashboard_start(&leaf.task, false).unwrap();
    assert_eq!(started["blocker"], "failed_checks", "{started}");
    assert_eq!(ready["blocker"], "failed_checks", "{ready}");
    fx.assert_resumed(&leaf, 1);
    assert!(refreshes(&fx).is_empty());
}

#[test]
fn a_forge_confirmed_base_tip_routes_the_next_pass_to_repair() {
    let fx = fixture();
    let leaf = fx.stopped_leaf(157, "review", Shelf::Review);
    fx.blocked(&leaf, PUBLISHED, BOT, false, &[SHARD]);
    record_inherited(&fx, &leaf, PUBLISHED, false);
    base(&fx, "base-1", true);
    fx.forge.0.lock().unwrap().refresh_outcome = Some(PullRequestRefreshOutcome::AlreadyUpToDate {
        head_sha: PUBLISHED.into(),
    });

    let drain = fx.drain();
    let pass = fx.pass(&drain, "review", true);
    assert_skip(&pass, &leaf.task, "base_contained");
    let ready = fx.fix_pr_readiness(&leaf.task, false);
    assert_eq!(ready["available"], true, "{ready}");
    let pass = fx.pass(&drain, "review", true);
    assert_eq!(started_of(&pass, &leaf.task)["blocker"], "failed_checks");
    fx.assert_resumed(&leaf, 1);
    assert_eq!(refreshes(&fx).len(), 1);
}

#[test]
fn withdrawn_suspicion_does_not_wait_on_the_base() {
    let fx = fixture();
    let leaf = fx.stopped_leaf(155, "review", Shelf::Review);
    fx.blocked(&leaf, PUBLISHED, BOT, false, &[SHARD]);
    record_inherited(&fx, &leaf, PUBLISHED, false);
    append_history(
        &fx.runtime,
        &leaf.task,
        vec![history_entry(
            orbit_types::workflow::CI_BASE_SUSPECT_RECLASSIFIED_EVENT,
            json!({
                "head": PUBLISHED, "check": format!("CI / {SHARD}"),
                "signature": "fail sandbox_profile_goldens",
                "from": "base-suspect", "to": "candidate",
                "base_sha": "base-0", "base_tip": "base-1", "pr_number": leaf.number
            })
            .to_string(),
        )],
    );
    base(&fx, "base-1", false);
    let pass = fx.pass(&fx.drain(), "review", true);
    assert_eq!(
        started_of(&pass, &leaf.task)["blocker"],
        "failed_checks",
        "{pass}"
    );
}

#[test]
fn a_repair_admission_supersedes_the_inherited_failure() {
    let fx = fixture();
    let leaf = fx.stopped_leaf(156, "review", Shelf::Review);
    fx.blocked(&leaf, PUBLISHED, BOT, false, &[SHARD]);
    record_inherited(&fx, &leaf, PUBLISHED, true);
    fx.record_attempts(&leaf, PUBLISHED, &leaf.run, 1);
    base(&fx, "base-1", false);
    let pass = fx.pass(&fx.drain(), "review", true);
    assert_eq!(
        started_of(&pass, &leaf.task)["blocker"],
        "failed_checks",
        "{pass}"
    );
}
