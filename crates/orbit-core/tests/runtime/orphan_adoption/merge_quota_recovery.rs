//! [ORB-35925] A delivery leaf held as `delivery_merge_quota_unsent`, with
//! proof that its merge never reached GitHub, is resumed by an owner drain
//! pass once the recorded reset has passed, with or without `--auto-fix`.
//! Recoveries after one reset are staggered: one per pass, oldest hold first,
//! at least the spacing apart, and none while the host's shared GitHub quota
//! record still reports the bucket exhausted. A leaf whose task another run
//! owns, that is on hold, whose merge may have been sent or has no unsent
//! proof, or whose drain lacks its `--complete` grant is left alone.

use chrono::{DateTime, TimeDelta};
use orbit_core::test_support::with_merge_quota_recovery_time;
use orbit_tools::github_quota::{self, GithubQuotaPolicy, GithubQuotaStore, RateLimitAnswer};
use orbit_types::task::{TaskDecision, TaskHoldInput, TaskHoldText};
use orbit_types::workflow::{
    MERGE_QUOTA_RECOVERY_EVENT, MergeQuotaRecoveryRecord, PR_COMPLETION_MUTATION_STARTED_EVENT,
    PR_COMPLETION_MUTATION_UNSENT_EVENT,
};

use super::out_of_run_auto_fix::{Leaf, LeafEnd, Shelf, append_history, fixture, history_entry};
use super::*;

const MERGE_QUOTA: &str = "delivery_merge_quota_unsent";

/// The resume a seeded pre-decision recovery names; no drain run has it.
const LEGACY_RESUME: &str = "jrun-legacy-resume";

/// A leaf whose merge of pull request `number` the local quota guard refused
/// until `reset`, held at `held_at`, with the matching unsent proof.
fn quota_leaf(fx: &Fixture, number: u64, held_at: DateTime<Utc>, reset: i64) -> Leaf {
    let leaf = fx.delivered_leaf(
        number,
        "done",
        Shelf::Review,
        LeafEnd::HeldAt(MERGE_QUOTA, held_at),
    );
    record_merge_attempt(fx, &leaf, "merge-1", Some(reset));
    leaf
}

/// Records a merge attempt of `leaf`'s pull request, and the proof that it
/// was never sent when `unsent_until` names the reset.
fn record_merge_attempt(fx: &Fixture, leaf: &Leaf, attempt: &str, unsent_until: Option<i64>) {
    let pr = leaf.number.to_string();
    let mut entries = vec![history_entry(
        PR_COMPLETION_MUTATION_STARTED_EVENT,
        json!({"operation": "merge", "attempt_id": attempt, "run_id": leaf.run, "pr_number": pr})
            .to_string(),
    )];
    if let Some(reset) = unsent_until {
        entries.push(history_entry(
            PR_COMPLETION_MUTATION_UNSENT_EVENT,
            json!({"attempt_id": attempt, "run_id": leaf.run, "pr_number": pr,
                "resource": "core", "reset_epoch_seconds": reset})
            .to_string(),
        ));
    }
    append_history(&fx.runtime, &leaf.task, entries);
}

fn pass_at(fx: &Fixture, drain: &str, completion: &str, now: DateTime<Utc>) -> Value {
    with_merge_quota_recovery_time(now, || fx.pass(drain, completion, false))
}

fn exhausted_store(fx: &Fixture, env: &orbit_common::Env) -> GithubQuotaStore {
    let store = GithubQuotaStore::new(fx._root.path().join("quota-records"));
    let policy = GithubQuotaPolicy::default();
    let account = github_quota::inherited_account_key(env);
    let seconds = u64::try_from(Utc::now().timestamp()).unwrap();
    // Claim the refresh interval locally so the guard consults only this fixture.
    store.refresh_if_due(&policy, &account, seconds, &|| {
        RateLimitAnswer::Unknown("fixture".into())
    });
    store.record_throttle(
        &policy,
        &account,
        github_quota::RESOURCE_CORE,
        &orbit_common::ProviderReadThrottle {
            reset_epoch_seconds: Some(seconds + 900),
            principal: Some("user ID 42".into()),
            ..Default::default()
        },
        seconds,
    );
    store
}

fn recovered(pass: &Value) -> Vec<String> {
    pass["merge_quota"]["started"]
        .as_array()
        .unwrap_or_else(|| panic!("{pass}"))
        .iter()
        .map(|entry| entry["task_id"].as_str().unwrap().to_string())
        .collect()
}

fn quota_skip(pass: &Value, task: &str) -> String {
    pass["merge_quota"]["skipped"]
        .as_array()
        .unwrap_or_else(|| panic!("{pass}"))
        .iter()
        .find(|entry| entry["task_id"] == task)
        .unwrap_or_else(|| panic!("missing skip for {task}: {pass}"))["reason"]
        .as_str()
        .unwrap()
        .to_string()
}

/// The recoveries drains recorded on `task`, besides seeded legacy ones, each
/// a typed decision with the same record mirrored in its note for older
/// readers.
fn recovery_records(fx: &Fixture, task: &str) -> Vec<MergeQuotaRecoveryRecord> {
    task::get_task_history(fx.runtime.stored(), task)
        .unwrap()
        .iter()
        .filter(|entry| {
            entry.event == MERGE_QUOTA_RECOVERY_EVENT
                && !entry.note.as_deref().unwrap().contains(LEGACY_RESUME)
        })
        .map(|entry| {
            let Some(TaskDecision::MergeQuotaRecovery(record)) = &entry.decision else {
                panic!("a recovery carries its typed decision: {entry:?}");
            };
            let note: MergeQuotaRecoveryRecord =
                serde_json::from_str(entry.note.as_deref().unwrap()).unwrap();
            assert_eq!(&note, record, "the note mirrors the decision");
            record.clone()
        })
        .collect()
}

/// A recovery of `leaf`'s pull request recorded before the typed decision,
/// by a resume that is not among the drain's recent runs.
fn legacy_recovery(leaf: &Leaf, reset: i64) -> String {
    json!({
        "pr_number": leaf.number.to_string(),
        "source_run_id": leaf.run,
        "resumed_run_id": LEGACY_RESUME,
        "reset_epoch_seconds": reset,
        "reset_at": DateTime::from_timestamp(reset, 0).unwrap(),
        "attempt": 1,
        "drain_run_id": "jrun-legacy-drain",
    })
    .to_string()
}

fn held_merges_recover_one_at_a_time_oldest_first_after_the_reset() {
    let mut fx = fixture();
    // Without inherited credentials, the guard keys the shared record by the
    // same account the drain's re-check resolves.
    let env = orbit_common::Env::from_vars(
        orbit_common::Env::capture()
            .utf8_vars()
            .filter(|(name, _)| !matches!(*name, "GH_HOST" | "GH_TOKEN" | "GITHUB_TOKEN")),
    );
    fx.runtime = orbit_core::test_support::with_runtime_env(fx.runtime.clone(), env.clone());
    let reset = Utc::now().timestamp() - 600;
    let reset_at = DateTime::from_timestamp(reset, 0).unwrap();
    let base = Utc::now() - TimeDelta::hours(2);
    // Created out of age order, so the pass's order is the holds' age.
    let middle = quota_leaf(&fx, 501, base + TimeDelta::minutes(20), reset);
    let oldest = quota_leaf(&fx, 502, base, reset);
    let newest = quota_leaf(&fx, 503, base + TimeDelta::minutes(40), reset);
    // An earlier recovery of the newest hold's pull request, written before
    // the typed decision, still counts; one beside another decision does not.
    let mut mismatched = history_entry(MERGE_QUOTA_RECOVERY_EVENT, legacy_recovery(&newest, reset));
    mismatched.decision = Some(TaskDecision::RunTransition {
        run_id: LEGACY_RESUME.into(),
        failure: None,
    });
    append_history(
        &fx.runtime,
        &newest.task,
        vec![
            history_entry(MERGE_QUOTA_RECOVERY_EVENT, legacy_recovery(&newest, reset)),
            mismatched,
        ],
    );
    let leaves = [&oldest, &middle, &newest];
    let drain = fx.drain();

    let early = pass_at(&fx, &drain, "done", reset_at - TimeDelta::seconds(1));
    for leaf in leaves {
        assert_eq!(quota_skip(&early, &leaf.task), "quota_reset_pending");
        fx.assert_not_resumed(leaf);
    }

    // A new window exhausted on the host's shared record holds the oldest.
    let now = Utc::now();
    let policy = GithubQuotaPolicy::default();
    let store = exhausted_store(&fx, &env);
    let exhausted = github_quota::with_scoped_guard(store.clone(), policy, || {
        pass_at(&fx, &drain, "done", now)
    });
    assert_eq!(quota_skip(&exhausted, &oldest.task), "quota_exhausted");
    assert_eq!(
        quota_skip(&exhausted, &middle.task),
        "merge_quota_staggered"
    );
    for leaf in leaves {
        fx.assert_not_resumed(leaf);
    }

    let first = pass_at(&fx, &drain, "done", now);
    assert_eq!(
        recovered(&first).as_slice(),
        std::slice::from_ref(&oldest.task),
        "{first}"
    );
    assert_eq!(quota_skip(&first, &middle.task), "merge_quota_staggered");
    assert_eq!(quota_skip(&first, &newest.task), "merge_quota_staggered");
    fx.assert_resumed(&oldest, 1);
    let resumed = &fx.retries(&oldest.run)[0];
    assert_eq!(
        resumed.input.as_ref().unwrap()["completion"],
        "done",
        "the recovery is the leaf's own resume"
    );
    let records = recovery_records(&fx, &oldest.task);
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(
        records[0],
        MergeQuotaRecoveryRecord {
            pr_number: oldest.number.to_string(),
            source_run_id: oldest.run.clone(),
            resumed_run_id: resumed.run_id.clone(),
            reset_epoch_seconds: u64::try_from(reset).unwrap(),
            reset_at,
            attempt: 1,
            drain_run_id: drain.clone(),
        }
    );

    // Within the spacing nothing else starts.
    let soon = pass_at(&fx, &drain, "done", now + TimeDelta::seconds(30));
    assert!(recovered(&soon).is_empty(), "{soon}");
    assert_eq!(quota_skip(&soon, &middle.task), "merge_quota_staggered");
    fx.assert_not_resumed(&middle);

    // Past the spacing and its jitter, the next oldest starts.
    let next = now + TimeDelta::seconds(76);
    let exhausted =
        github_quota::with_scoped_guard(store, policy, || pass_at(&fx, &drain, "done", next));
    assert_eq!(quota_skip(&exhausted, &middle.task), "quota_exhausted");
    fx.assert_not_resumed(&middle);
    let second = pass_at(&fx, &drain, "done", next);
    assert_eq!(
        recovered(&second).as_slice(),
        std::slice::from_ref(&middle.task),
        "{second}"
    );
    fx.assert_resumed(&middle, 1);
    let third = pass_at(&fx, &drain, "done", next + TimeDelta::seconds(30));
    assert!(recovered(&third).is_empty(), "{third}");
    fx.assert_not_resumed(&newest);
    assert_eq!(fx.status(&newest.task), TaskStatus::Review);
    let third = pass_at(&fx, &drain, "done", next + TimeDelta::seconds(76));
    assert_eq!(
        recovered(&third).as_slice(),
        std::slice::from_ref(&newest.task),
        "{third}"
    );
    let records = recovery_records(&fx, &newest.task);
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(
        records[0].attempt, 2,
        "the legacy recovery counts and the mismatched one does not"
    );
    assert_eq!(records[0].resumed_run_id, fx.retries(&newest.run)[0].run_id);
}

fn held_merges_that_are_owned_held_or_maybe_sent_are_left_alone() {
    let fx = fixture();
    let reset = Utc::now().timestamp() - 600;
    let held_at = Utc::now() - TimeDelta::hours(1);
    let owned = quota_leaf(&fx, 601, held_at, reset);
    // A live delivery of the task with another one owns it.
    let other = quota_leaf(&fx, 602, held_at, reset).task;
    fx.jobs
        .insert_job_run(
            "task_pr_pipeline",
            1,
            Utc::now(),
            Some(json!({"task_ids": [owned.task, other], "completion": "done"})),
            None,
        )
        .unwrap();
    let tagged = quota_leaf(&fx, 603, held_at, reset);
    task::update_task_as_human(
        &fx.runtime,
        &tagged.task,
        orbit_core::app::task::TaskUpdateParams {
            tags: Some(vec!["no-drain".into()]),
            ..Default::default()
        },
        "human:fixture".into(),
    )
    .unwrap();
    let on_hold = quota_leaf(&fx, 606, held_at, reset);
    task::update_task_as_human(
        &fx.runtime,
        &on_hold.task,
        orbit_core::app::task::TaskUpdateParams {
            hold: Some(TaskHoldInput::Set(TaskHoldText {
                reason: "Wait for the vendor".into(),
                until: "Release is confirmed".into(),
            })),
            ..Default::default()
        },
        "human:fixture".into(),
    )
    .unwrap();
    let pr_owned = quota_leaf(&fx, 607, held_at, reset);
    let pr_owner = fx.review_leaf(607);
    fx.jobs
        .insert_job_run(
            orbit_types::workflow::TASK_LANDING_PIPELINE_JOB,
            1,
            Utc::now(),
            Some(json!({"task_ids": [pr_owner.task], "completion": "done"})),
            None,
        )
        .unwrap();
    // A later merge attempt with no unsent proof may have reached GitHub.
    let sent = quota_leaf(&fx, 604, held_at, reset);
    record_merge_attempt(&fx, &sent, "merge-2", None);
    let unproven = fx.delivered_leaf(605, "done", Shelf::Review, LeafEnd::Held(MERGE_QUOTA));
    let drain = fx.drain();

    let pass = pass_at(&fx, &drain, "done", Utc::now());
    assert_eq!(quota_skip(&pass, &owned.task), "live_run");
    assert_eq!(quota_skip(&pass, &tagged.task), "task_hold");
    assert_eq!(quota_skip(&pass, &on_hold.task), "task_hold");
    assert_eq!(quota_skip(&pass, &pr_owned.task), "live_pr");
    assert_eq!(quota_skip(&pass, &sent.task), "merge_maybe_sent");
    assert_eq!(quota_skip(&pass, &unproven.task), "no_unsent_proof");
    for leaf in [&owned, &tagged, &on_hold, &pr_owned, &sent, &unproven] {
        fx.assert_not_resumed(leaf);
        assert!(recovery_records(&fx, &leaf.task).is_empty());
    }

    // A drain without `--complete` does not resume a `--complete` leaf.
    let plain = pass_at(&fx, &drain, "review", Utc::now());
    assert_eq!(plain["merge_quota"]["hold_reason"], "authority", "{plain}");
    assert!(recovered(&plain).is_empty(), "{plain}");
}

/// A recovery record that cannot be read refuses the merge it would number
/// and space.
fn an_unreadable_recovery_record_refuses_the_recovery() {
    let fx = fixture();
    let reset = Utc::now().timestamp() - 600;
    let leaf = quota_leaf(&fx, 608, Utc::now() - TimeDelta::hours(1), reset);
    let record = history_entry(MERGE_QUOTA_RECOVERY_EVENT, "{".into());
    append_history(&fx.runtime, &leaf.task, vec![record.clone()]);

    let pass = pass_at(&fx, &fx.drain(), "done", Utc::now());
    assert_eq!(quota_skip(&pass, &leaf.task), "store_unreadable");
    let detail = pass["merge_quota"]["skipped"][0]["detail"]
        .as_str()
        .unwrap();
    assert!(
        detail.contains(MERGE_QUOTA_RECOVERY_EVENT) && detail.contains(&record.at.to_rfc3339()),
        "{pass}"
    );
    fx.assert_not_resumed(&leaf);
}

/// A local base-refresh merge recorded before the refused merge sent no merge,
/// so it does not make the held merge "maybe sent".
fn a_local_base_refresh_merge_does_not_block_a_merge_recovery() {
    let fx = fixture();
    let reset = Utc::now().timestamp() - 600;
    let leaf = quota_leaf(&fx, 609, Utc::now() - TimeDelta::hours(1), reset);
    append_history(
        &fx.runtime,
        &leaf.task,
        vec![history_entry(
            PR_COMPLETION_MUTATION_STARTED_EVENT,
            json!({"operation": "base_refresh_merge", "attempt_id": "refresh-1",
                "run_id": leaf.run, "pr_number": leaf.number.to_string()})
            .to_string(),
        )],
    );

    let pass = pass_at(&fx, &fx.drain(), "done", Utc::now());
    let skip = pass["merge_quota"]["skipped"]
        .as_array()
        .unwrap_or_else(|| panic!("{pass}"))
        .iter()
        .find(|entry| entry["task_id"] == leaf.task.as_str())
        .map(|entry| entry["reason"].clone());
    assert_ne!(
        skip,
        Some(json!("merge_maybe_sent")),
        "a local base refresh is not a merge that may have been sent: {pass}"
    );
}

fn a_missing_checkout_does_not_starve_the_next_merge() {
    let fx = fixture();
    let now = Utc::now();
    let reset = now.timestamp() - 600;
    let first = quota_leaf(&fx, 701, now - TimeDelta::hours(2), reset);
    let next = quota_leaf(&fx, 702, now - TimeDelta::hours(1), reset);
    let mut state = fx.state(&first.run);
    state.pipeline["worktree"]["workspace_path"] = json!(fx._root.path().join("gone"));
    state.record_step(
        0,
        JobRunState::Success,
        Some(state.pipeline["worktree"].clone()),
        None,
    );
    fx.jobs.write_run_state(&first.run, &state).unwrap();
    let pass = pass_at(&fx, &fx.drain(), "done", now);
    assert_eq!(recovered(&pass), vec![next.task], "{pass}");
    fx.assert_not_resumed(&first);
}

crate::scenario_table!(
    merge_quota_recovery_scenarios,
    a_missing_checkout_does_not_starve_the_next_merge,
    an_unreadable_recovery_record_refuses_the_recovery,
    held_merges_recover_one_at_a_time_oldest_first_after_the_reset,
    held_merges_that_are_owned_held_or_maybe_sent_are_left_alone,
    a_local_base_refresh_merge_does_not_block_a_merge_recovery,
);
