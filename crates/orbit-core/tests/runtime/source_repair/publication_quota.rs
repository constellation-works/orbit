//! A pull request GitHub quota keeps unread holds publication until the reset.

use chrono::Utc;
use orbit_common::{Env, OrbitError, ProviderReadThrottle};
use orbit_core::app::task::{self, OperatorRequeueDisposition};
use orbit_engine::{RunLifecycle, TaskAutomationUpdate};
use orbit_tools::github_quota::{self, GithubQuotaPolicy, GithubQuotaStore};
use orbit_types::task::TaskStatus;
use orbit_types::workflow::{ClaimFailureClass, DeliveryRefusal, JobRunState};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use super::fixture::complete_terminal_timing;
use super::publication::Publication;
use crate::external_merge_fixture::{BOT, FakeForge};

/// GitHub's answer to an authenticated read once the quota is used up.
const THROTTLED: &str = "gh: API rate limit exceeded for user ID 42. (HTTP 403)\n";

fn now() -> u64 {
    u64::try_from(Utc::now().timestamp()).unwrap()
}

fn throttled_until(reset: u64) -> String {
    format!("{THROTTLED}X-RateLimit-Reset: {reset}\nX-RateLimit-Resource: core\n")
}

/// A pushed candidate whose provider answers the pull request's current state,
/// except that read `n` fails with the text of `refusal-<n>` when it exists,
/// and answers `answer-<n>` when that exists.
fn pushed() -> Publication {
    let mut p = Publication::new();
    std::fs::write(&p.f.answer, p.current.to_string()).unwrap();
    p.input["run_id"] = json!(p.id);
    let root = p.f._root.path().to_path_buf();
    let gh = root.join("bin/gh");
    let script = std::fs::read_to_string(&gh).unwrap().replacen(
        "#!/bin/sh\n",
        &format!(
            "#!/bin/sh\ncase \"$1 $2\" in\n\
             'api rate_limit') exit 1;;\n 'auth token') echo fixture-token; exit 0;;\nesac\n\
             echo read >> '{0}/quota-reads'\n\
             n=$(($(wc -l < '{0}/quota-reads')))\n\
             if [ -f \"{0}/refusal-$n\" ]; then cat \"{0}/refusal-$n\" >&2; exit 1; fi\n\
             if [ -f \"{0}/answer-$n\" ]; then cat \"{0}/answer-$n\"; exit 0; fi\n",
            root.display()
        ),
        1,
    );
    std::fs::write(gh, script).unwrap();
    p
}

fn refuse_read(p: &Publication, read: usize, text: &str) {
    std::fs::write(p.f._root.path().join(format!("refusal-{read}")), text).unwrap();
}

/// Open the pull request, recording each wait and running `on_wait` in it.
fn open(
    p: &Publication,
    on_wait: impl Fn() + 'static,
) -> (Result<Value, OrbitError>, Vec<Duration>) {
    let waits = Rc::new(RefCell::new(Vec::new()));
    let seen = waits.clone();
    let result = orbit_engine::test_support::with_vcs_retry_wait(
        move |delay| {
            seen.borrow_mut().push(delay);
            on_wait();
        },
        || p.open(),
    );
    let waits = waits.borrow().clone();
    (result, waits)
}

fn messages(p: &Publication) -> Vec<String> {
    task::get_task_comments(p.f.runtime.stored(), &p.f.task)
        .unwrap()
        .into_iter()
        .map(|comment| comment.message)
        .collect()
}

/// The hold was told once, with its cause and reset, and nothing failed.
#[track_caller]
fn assert_held_comment(p: &Publication, reset: Option<u64>) {
    let messages = messages(p);
    let held = messages
        .iter()
        .filter(|message| message.starts_with("Pull request #4818 could not be read"))
        .collect::<Vec<_>>();
    assert_eq!(held.len(), 1, "{messages:?}");
    if let Some(reset) = reset {
        let at = chrono::DateTime::from_timestamp(i64::try_from(reset).unwrap(), 0)
            .unwrap()
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        assert!(
            held[0].contains(&format!("reads resume at {at}")),
            "{}",
            held[0]
        );
    }
    assert!(
        !messages
            .iter()
            .any(|message| message.contains("identity changed")
                || message.contains("handoff failed")),
        "{messages:?}"
    );
}

#[track_caller]
fn assert_wait_near(wait: Duration, seconds: u64) {
    assert!(
        (seconds - 60..=seconds).contains(&wait.as_secs()),
        "waited {wait:?}, not until the reset {seconds} s away"
    );
}

fn local_guard_refusal_waits_for_the_reset_and_publishes() {
    let mut p = pushed();
    let env = Env::capture();
    let env = Env::from_vars(
        env.utf8_vars()
            .filter(|(name, _)| !matches!(*name, "GH_HOST" | "GH_TOKEN" | "GITHUB_TOKEN")),
    );
    p.f.runtime = orbit_core::test_support::with_runtime_env(p.f.runtime.clone(), env.clone());
    let records = p.f._root.path().join("quota-records");
    let store = GithubQuotaStore::new(records.clone());
    let policy = GithubQuotaPolicy::default();
    let account = github_quota::inherited_account_key(&env);
    let reset = now() + 1800;
    for resource in [github_quota::RESOURCE_CORE, github_quota::RESOURCE_GRAPHQL] {
        store.record_throttle(
            &policy,
            &account,
            resource,
            &ProviderReadThrottle {
                reset_epoch_seconds: Some(reset),
                ..Default::default()
            },
            now(),
        );
    }
    let reads = p.f._root.path().join("quota-reads");
    let on_wait = move || {
        assert!(!reads.exists(), "the guard refused before calling GitHub");
        std::fs::remove_dir_all(&records).unwrap();
    };
    let (opened, waits) = github_quota::with_scoped_guard(store, policy, || open(&p, on_wait));
    let opened = opened.unwrap();
    assert_eq!(opened["pr_reused"], true);
    assert_eq!(opened["pr_created"], false);
    assert_eq!(waits.len(), 1);
    assert_wait_near(waits[0], 1800);
    assert_held_comment(&p, Some(reset));
    p.unchanged(&p.state);
}

/// Either read before the first write may be refused. Both holds are followed
/// by a complete identity check.
fn throttled_answer_waits_and_rechecks_before_publishing() {
    for refused in [1, 2] {
        let p = pushed();
        let reset = now() + 1800;
        refuse_read(&p, refused, &throttled_until(reset));
        let (opened, waits) = open(&p, || {});
        assert_eq!(opened.unwrap()["pr_reused"], true, "read {refused}");
        assert_eq!(waits.len(), 1, "read {refused}");
        assert_wait_near(waits[0], 1800);
        assert_held_comment(&p, Some(reset));
        let records = p.evidence();
        assert_eq!(records.len(), 3, "read {refused}");
        for (index, record) in records.iter().enumerate() {
            let held = index + 1 == refused;
            let decision = if held { "waiting" } else { "settled" };
            assert_eq!(record["settling"]["decision"], decision, "read {refused}");
            if held {
                assert_eq!(record["settling"]["reserved_delay_seconds"], 0);
                assert_eq!(record["quota_hold"]["reset_epoch_seconds"], reset);
            }
        }
        p.unchanged(&p.state);
    }
}

fn identity_changed_during_the_hold_is_refused() {
    for refused in [1, 2] {
        let p = pushed();
        refuse_read(&p, refused, &throttled_until(now() + 1800));
        let answer = p.f.answer.clone();
        let mut foreign = p.current.clone();
        foreign["headRefName"] = json!("other");
        let (result, waits) = open(&p, move || {
            std::fs::write(&answer, foreign.to_string()).unwrap();
        });
        let error = result.unwrap_err().to_string();
        assert!(
            error.contains("identity changed (headRefName)"),
            "read {refused}: {error}"
        );
        assert_eq!(waits.len(), 1);
        assert_eq!(p.last_evidence()["settling"]["decision"], "refused");
        p.unchanged(&p.state);
    }
}

/// The last read before the reuse decides it: a pull request that changed after
/// the first check is refused there, straight away or after a hold.
fn last_answer_before_the_reuse_is_checked() {
    for (field, value) in [
        ("headRefOid", json!("a".repeat(40))),
        ("number", json!(4819)),
    ] {
        for held in [false, true] {
            let p = pushed();
            let mut changed = p.current.clone();
            changed[field] = value.clone();
            // A draft would be edited, so a refusal must come before that.
            changed["isDraft"] = json!(true);
            if held {
                refuse_read(&p, 2, &throttled_until(now() + 1800));
            }
            let last = if held { 3 } else { 2 };
            let path = p.f._root.path().join(format!("answer-{last}"));
            std::fs::write(path, changed.to_string()).unwrap();
            let (result, waits) = open(&p, || {});
            let error = result.unwrap_err().to_string();
            assert!(
                error.contains(&format!("identity changed ({field})")),
                "held {held}: {error}"
            );
            assert_eq!(waits.len(), usize::from(held));
            p.unchanged(&p.state);
        }
    }
}

/// A reset already past never lets a still-refused read repeat at once.
fn repeated_refusals_back_off() {
    let p = pushed();
    for read in 1..=3 {
        refuse_read(&p, read, &throttled_until(now() - 30));
    }
    let (opened, waits) = open(&p, || {});
    assert_eq!(opened.unwrap()["pr_reused"], true);
    assert_eq!(
        waits.iter().map(Duration::as_secs).collect::<Vec<_>>(),
        [1, 60, 120]
    );
    assert_held_comment(&p, None);
    p.unchanged(&p.state);
}

fn reset_past_the_bound_holds_the_run() {
    let p = pushed();
    refuse_read(&p, 1, &throttled_until(now() + 3 * 3600));
    let (result, waits) = open(&p, || {});
    let error = result.unwrap_err();
    assert!(
        matches!(
            error,
            OrbitError::DeliveryRefused {
                refusal: DeliveryRefusal::ForgeObservationUnavailable,
                ..
            }
        ),
        "{error:?}"
    );
    let text = error.to_string();
    assert!(text.contains("#4818 could not be read"), "{text}");
    assert!(text.contains("reads resume at"), "{text}");
    assert!(!text.contains("identity changed"), "{text}");
    assert!(waits.is_empty());
    assert_eq!(
        ClaimFailureClass::of_step_failure(
            Some(DeliveryRefusal::ForgeObservationUnavailable.error_code()),
            Some(&text),
        ),
        Some(ClaimFailureClass::Transient),
        "a claimed run releases its task instead of blaming the candidate"
    );
    let messages = messages(&p);
    assert!(
        messages
            .iter()
            .any(|message| message.contains("held because the pull request could not be read")),
        "{messages:?}"
    );
    p.unchanged(&p.state);
}

fn unreadable_answer_without_a_rate_limit_does_not_wait() {
    let p = pushed();
    refuse_read(&p, 1, "gh: Not Found (HTTP 404)\n");
    let (result, waits) = open(&p, || {});
    let text = result.unwrap_err().to_string();
    assert!(text.contains("#4818 could not be read"), "{text}");
    assert!(text.contains("no rate limit"), "{text}");
    assert!(!text.contains("identity changed"), "{text}");
    assert!(waits.is_empty());
    let evidence = p.last_evidence();
    assert_eq!(
        evidence["settling"]["refusal_reason"],
        "pull_request_unreadable"
    );
    assert_eq!(evidence["quota_hold"], Value::Null);
    p.unchanged(&p.state);
}

/// Publication of an explicit repair held on quota at `pr_open`, after its
/// push, with the run finalized and its task still `in-progress`.
fn held_at_pr_open() -> Publication {
    let p = pushed();
    refuse_read(&p, 1, &throttled_until(now() + 3 * 3600));
    open(&p, || {}).0.unwrap_err();
    let stored = p.f.runtime.stored();
    let mut run = orbit_core::app::run::show_job_run_observed(stored, &p.id).unwrap();
    run.state = JobRunState::Held;
    run.pid = None;
    run.finished_at = Some(Utc::now());
    complete_terminal_timing(&mut run);
    let workspace = p.f.runtime.base().workspace_id().unwrap();
    stored
        .sqlite_store()
        .unwrap()
        .write(|tx| tx.job_run().put(&workspace, &run, None))
        .unwrap();
    // The fixture drives actions directly and records only `push`; inspection
    // reads the setup checkpoint before it looks for `pr_open`.
    let mut state = orbit_core::app::run::read_run_state(stored, &p.id)
        .unwrap()
        .unwrap();
    let setup = json!({"job_run_id": p.id});
    state.record_step(0, JobRunState::Success, Some(setup.clone()), None);
    state.record_pipeline_output("worktree", setup);
    orbit_core::app::run::write_run_state(stored, &p.id, &state).unwrap();
    assert_eq!(status(&p), TaskStatus::InProgress);
    p
}

fn status(p: &Publication) -> TaskStatus {
    task::get_task(p.f.runtime.stored(), &p.f.task)
        .unwrap()
        .status
}

#[track_caller]
fn assert_inspection_refused(p: &Publication, run_id: &str, reason: &str) {
    let error = orbit_core::adapter::tool_execution::run_tool_as_human(
        &p.f.runtime,
        "orbit.workflow.run.resume",
        json!({"id": run_id, "source_repair": {"action": "inspect", "task_id": p.f.task}}),
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains(reason), "{error}");
}

fn held_repair_has_no_resume_or_inspection_route() {
    let p = held_at_pr_open();
    assert_inspection_refused(&p, &p.id, "task status does not allow source repair");
    assert_inspection_refused(
        &p,
        &p.f.source.run_id,
        "newer execution has candidate/publication evidence",
    );
    let resume =
        orbit_core::app::run::submit_resume_run(&p.f.runtime, &p.id, Some("operator"), None)
            .unwrap_err()
            .to_string();
    assert!(resume.contains("covers one attempt only"), "{resume}");
    for moved in [TaskStatus::Blocked, TaskStatus::Review] {
        orbit_core::test_support::EngineHost::new(&p.f.runtime)
            .apply_task_automation_update(
                &p.f.task,
                TaskAutomationUpdate {
                    status: Some(moved),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_inspection_refused(&p, &p.id, "source lacks pr_open evidence");
    }
}

fn operator_can_discard_a_held_repair_while_in_progress() {
    let p = held_at_pr_open();
    let reply = task::requeue_task_as_operator(
        &p.f.runtime,
        &p.f.task,
        "start over",
        OperatorRequeueDisposition::DiscardCandidate,
        Some("human:operator"),
    )
    .unwrap();
    assert_eq!(reply["candidate_discarded"], true);
    assert_eq!(status(&p), TaskStatus::Backlog);
}

fn operator_can_settle_a_hand_merged_held_repair() {
    let p = held_at_pr_open();
    let mut merge = FakeForge::merged(
        4818,
        format!("orbit/{}-8a736694", p.f.task),
        format!("Delivers {}", p.f.task),
        BOT,
        "main",
    );
    merge.url = "https://github.com/owner/repository/pull/4818".into();
    merge.head_sha = p.current["headRefOid"].as_str().unwrap().into();
    let forge = FakeForge::default();
    forge.0.lock().unwrap().recent.push(merge);
    let runtime = orbit_core::runtime::with_task_pr_forge(p.f.runtime.clone(), Arc::new(forge));
    let settled = task::settle_externally_merged_task(&runtime, &p.f.task).unwrap();
    assert_eq!(settled.previous_status, TaskStatus::InProgress);
    assert_eq!(status(&p), TaskStatus::Done);
}

crate::scenario_table!(
    publication_quota_scenarios,
    held_repair_has_no_resume_or_inspection_route,
    operator_can_discard_a_held_repair_while_in_progress,
    operator_can_settle_a_hand_merged_held_repair,
    local_guard_refusal_waits_for_the_reset_and_publishes,
    throttled_answer_waits_and_rechecks_before_publishing,
    identity_changed_during_the_hold_is_refused,
    last_answer_before_the_reuse_is_checked,
    repeated_refusals_back_off,
    reset_past_the_bound_holds_the_run,
    unreadable_answer_without_a_rate_limit_does_not_wait,
);
