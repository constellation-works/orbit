//! [ORB-14434] A before-PR review whose only failure is a required check the
//! pinned base fails the same way holds the task for the red base instead of
//! blocking it, through the real settlement, failure handoff, admission and
//! candidate resume over a temp repository. [ORB-15546] One that fails only
//! tests the base fails too continues as known red instead, before the PR and
//! before landing.

use chrono::Utc;
use orbit_core::app::task;
use orbit_core::app::task::TaskUpdateParams;
use orbit_engine::Dispatch;
use orbit_engine::RunLifecycle;
use orbit_engine::execute_deterministic_action;
use orbit_types::task::TaskDecision;
use orbit_types::task::{TaskComplexity, TaskStatus};
use orbit_types::workflow::{
    BASELINE_RED_HOLD_EVENT, BaselineRedFailures, BaselineRedHold, HostCandidateOverride,
    HostKnownRed, KNOWN_RED_VALIDATION_EVENT, KnownRedValidation, PipelineState,
    REVIEW_BASELINE_ARTIFACT, REVIEW_GATE_ARTIFACT, ReviewCertificate, ReviewVerdict,
    ValidationOutcome, is_baseline_red_failure,
};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::Path;

use super::review_before_landing::published;
use super::review_gate_audit::Fixture;
use crate::scenarios::Outcome;

/// The check the workspace requires beyond the host-required commands. It
/// always fails `suite::broken`, and fails `suite::regressed` when the
/// candidate's file says so. The red check also logs each
/// directory it ran in to [`CHECK_CWD_LOG`] in the Git common directory.
const CHECK: &str = "sh check.sh";

const CHECK_CWD_LOG: &str = "check-cwd.log";

const RED: &str = "#!/bin/sh\npwd -P >> \"$(git rev-parse --path-format=absolute --git-common-dir)/check-cwd.log\"\n\
                   echo 'test suite::broken ... FAILED'\n\
                   if grep -q regressed candidate.txt; then echo 'test suite::regressed ... FAILED'; fi\n\
                   exit 1\n";

/// [`RED`]'s failure as a build error rather than a failed test: it names no
/// test, so a base that shares it holds the candidate [ORB-15546].
const RED_BUILD: &str = "#!/bin/sh\npwd -P >> \"$(git rev-parse --path-format=absolute --git-common-dir)/check-cwd.log\"\n\
                         echo 'error: suite::broken does not build'\n\
                         echo '  --> src/lib.rs:1:1'\n\
                         exit 1\n";

/// The failure [`RED_BUILD`] names.
const BUILD_FAILURE: &str = "src/lib.rs:1:1: error: suite::broken does not build";

/// Fails `suite::flaky` everywhere and `suite::broken` wherever the
/// candidate's file does not say `mended`: the candidate fails a subset of
/// the base's tests [ORB-15546].
const RED_SUBSET: &str = "#!/bin/sh\n\
                          grep -q mended candidate.txt || echo 'test suite::broken ... FAILED'\n\
                          echo 'test suite::flaky ... FAILED'\n\
                          exit 1\n";

const GREEN_ON_BASE: &str = "#!/bin/sh\n\
                             if grep -q after candidate.txt; then echo 'test suite::broken ... FAILED'; exit 1; fi\n\
                             exit 0\n";

const GREEN: &str = "#!/bin/sh\nexit 0\n";

/// Passes everywhere, reporting that it executed no test [ORB-15122].
const NO_TESTS: &str = "#!/bin/sh\n\
                        printf '{\"schema_version\":1,\"selection\":{\"packages\":[]},\"tests_run\":0}' \
                        > \"$ORBIT_VALIDATION_SUMMARY\"\nexit 0\n";

pub(super) fn git(repo: &Path, args: &[&str]) -> String {
    let mut command = crate::git_test_support::command();
    let output = command.args(args).current_dir(repo).output().unwrap();
    assert!(output.status.success(), "git {args:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap().trim().to_string()
}

/// The `[review]` setting that lets settlement rerun [`CHECK`].
const BASELINE_COMMANDS: &str = "baseline_commands = [\"sh check.sh\"]\n";

/// A before-PR gated task whose base carries `check` as `check.sh`, with the
/// candidate (`after`, then `candidate` when that differs, in
/// `candidate.txt`) rebased onto it. Settlement may rerun [`CHECK`].
pub(super) fn fixture(check: &str, candidate: &str) -> Fixture {
    with_checks(
        Fixture::new_with_config(&[], BASELINE_COMMANDS),
        check,
        candidate,
    )
}

/// `fixture`'s base given `check` as `check.sh`, with the candidate rebased
/// onto it as [`fixture`] describes.
fn with_checks(fixture: Fixture, check: &str, candidate: &str) -> Fixture {
    let repo = &fixture.repo;
    git(repo, &["checkout", "--quiet", "main"]);
    std::fs::write(repo.join("check.sh"), check).unwrap();
    // A check the host does not trust: it marks that it ran.
    std::fs::write(
        repo.join("untrusted.sh"),
        "#!/bin/sh\ntouch .orbit/tmp/untrusted-ran\nexit 1\n",
    )
    .unwrap();
    git(repo, &["add", "check.sh", "untrusted.sh"]);
    git(repo, &["commit", "--quiet", "-m", "base adds its checks"]);
    git(repo, &["checkout", "--quiet", "candidate"]);
    git(repo, &["rebase", "--quiet", "main"]);
    if candidate != "after\n" {
        std::fs::write(repo.join("candidate.txt"), candidate).unwrap();
        git(repo, &["commit", "--quiet", "-am", "candidate change"]);
    }
    fixture
}

/// The reviewer's report: `command` failed on the candidate and, it claims,
/// on the pinned base the same way.
fn claim_report(fixture: &Fixture, command: &str, sources: &[&str]) -> Value {
    json!({
        "schema_version": 1,
        "attempt_id": fixture.input["admission"]["attempt_id"],
        "verdict": "reject",
        "summary": "The candidate is sound; the check fails on the base too.",
        "findings": [],
        "validation": [{
            "id": "V1", "command": command, "outcome": "failed", "role": "required",
            "sources": sources,
            "baseline": {
                "base_commit": fixture.input["admission"]["base_sha"],
                "outcome": "failed",
                "failures": ["suite::broken"],
            },
        }],
        "escalation": "The required check fails on the pinned base.",
    })
}

fn certificate(fixture: &Fixture) -> ReviewCertificate {
    serde_json::from_slice(
        &task::get_task_artifact(
            fixture.runtime.stored(),
            &fixture.task_id,
            REVIEW_GATE_ARTIFACT,
        )
        .unwrap()
        .unwrap()
        .content,
    )
    .unwrap()
}

/// Settle a report claiming a red base and return the step's failure text.
fn settle_claim(fixture: &mut Fixture, command: &str, sources: &[&str]) -> String {
    fixture.admit();
    fixture.put_report(&claim_report(fixture, command, sources));
    fixture
        .settle()
        .expect_err("a failed required check never passes")
        .to_string()
}

/// The admission snapshot's entry for the fixture's task.
fn readiness(fixture: &Fixture) -> Value {
    let readiness = orbit_core::unit::workspace_auto::workspace_auto_readiness(
        &fixture.runtime,
        &[],
        None,
        50,
        &[],
    )
    .unwrap();
    readiness["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["task_id"] == fixture.task_id.as_str())
        .cloned()
        .expect("task in readiness")
}

/// The check fails to build on the candidate and the base alike. A build
/// error names no test, so the failure is not known red [ORB-15546]: the
/// candidate is held for the red base.
fn a_check_failing_identically_on_the_pinned_base_holds_the_kept_candidate() {
    let mut fixture = with_checks(
        Fixture::new_with_config(&[CHECK], BASELINE_COMMANDS),
        RED_BUILD,
        "after\n",
    );
    let candidate = git(&fixture.repo, &["rev-parse", "HEAD"]);
    let failure = settle_claim(&mut fixture, CHECK, &["check.sh"]);
    let base_sha = fixture.input["admission"]["base_sha"]
        .as_str()
        .unwrap()
        .to_string();
    let run_id = fixture.input["job_run_id"].as_str().unwrap().to_string();

    assert!(
        is_baseline_red_failure(None, Some(&failure)),
        "the refusal is typed for the red base: {failure}"
    );
    // [ORB-14805] The base rerun ran in a checkout outside the Git common
    // directory: the Linux Git protection scan refuses every symlink under
    // it, so a base checkout there failed every sandboxed Git consumer.
    let common = fixture.repo.join(".git").canonicalize().unwrap();
    let ran_in = std::fs::read_to_string(common.join(CHECK_CWD_LOG)).unwrap();
    let repo = fixture.repo.canonicalize().unwrap();
    assert!(
        ran_in.lines().any(|cwd| Path::new(cwd) != repo),
        "the check reran on a base checkout: {ran_in}"
    );
    assert!(
        ran_in
            .lines()
            .all(|cwd| !Path::new(cwd).starts_with(&common)),
        "no check ran inside the Git common directory: {ran_in}"
    );
    let hold = BaselineRedHold::from_text(&failure).expect("the refusal names its hold");
    assert_eq!(
        hold,
        BaselineRedHold {
            base_ref: "main".into(),
            base_sha: base_sha.clone(),
            command: CHECK.into(),
            run_id: run_id.clone(),
            selection: None,
            failures: BaselineRedFailures::new([BUILD_FAILURE.into()], ""),
        }
    );
    assert!(
        failure.contains(&format!("failing: `{BUILD_FAILURE}`")),
        "[ORB-15374] the refusal names the failure on the base: {failure}"
    );
    let settled = certificate(&fixture);
    assert_eq!(settled.verdict, ReviewVerdict::Reject, "the verdict stands");
    assert_eq!(settled.baseline_red, vec![hold.clone()]);
    assert!(settled.known_red.is_empty(), "{:?}", settled.known_red);
    assert_eq!(settled.final_candidate.commit, candidate);

    // The pipeline's failure handoff receives the typed refusal.
    let handoff = execute_deterministic_action(
        &orbit_core::test_support::EngineHost::new(&fixture.runtime),
        "pr_failure_handoff",
        &json!({}),
        &json!({
            "failed_step_id": "review_gate_settle",
            "error_code": "deterministic_action_refused",
            "error_message": failure,
            "run_id": run_id,
            "job_input": {"task_ids": [fixture.task_id]},
            "pipeline": {"worktree": {
                "job_run_id": run_id, "workspace_path": fixture.input["workspace_path"],
            }},
        }),
        false,
        &HashMap::new(),
        None,
    )
    .unwrap();
    assert_eq!(handoff["decision"], "held_baseline_red", "{handoff}");
    assert_eq!(handoff["candidate_preserved"], true, "{handoff}");
    assert_eq!(handoff["pr_created"], false, "{handoff}");
    let task = task::get_task(fixture.runtime.stored(), &fixture.task_id).unwrap();
    assert_eq!(
        task.status,
        TaskStatus::Backlog,
        "held, neither rejected nor blocked"
    );
    let history = task::get_task_history(fixture.runtime.stored(), &fixture.task_id).unwrap();
    let latest = history
        .iter()
        .rev()
        .find(|entry| entry.to_status.is_some())
        .unwrap();
    assert_eq!(latest.event, BASELINE_RED_HOLD_EVENT);
    assert_eq!(
        latest.note.as_deref().and_then(BaselineRedHold::from_text),
        Some(hold.clone())
    );
    assert_eq!(git(&fixture.repo, &["rev-parse", "HEAD"]), candidate);
    // Assessed, so admission reaches the red-base check.
    task::update_task_with_identity(
        &fixture.runtime,
        &fixture.task_id,
        TaskUpdateParams {
            complexity: Some(TaskComplexity::Low),
            ..Default::default()
        },
        Some("codex".into()),
        None,
    )
    .unwrap();
    let held = readiness(&fixture);
    assert_eq!(
        held["reason"], "baseline_red_hold",
        "admission withholds the task while the base is red"
    );
    assert!(
        held["detail"]
            .as_str()
            .is_some_and(|detail| detail.contains(&format!("`{BUILD_FAILURE}`"))),
        "[ORB-15374] the readiness detail names the failure on the base: {held}"
    );

    // The executor records the handoff as the run's failure activity.
    let mut state = orbit_core::app::run::read_run_state(fixture.runtime.stored(), &run_id)
        .unwrap()
        .unwrap_or_else(|| {
            PipelineState::new(run_id.clone(), "task_pr_pipeline".into(), json!({}))
        });
    state.record_failure_activity(
        "pr_failure_handoff".into(),
        "review_gate_settle".into(),
        handoff,
    );
    orbit_core::app::run::write_run_state(fixture.runtime.stored(), &run_id, &state).unwrap();

    // The base turns green: the hold lifts, and the next delivery resumes
    // the kept candidate without implementing again.
    git(&fixture.repo, &["checkout", "--quiet", "main"]);
    std::fs::write(fixture.repo.join("check.sh"), GREEN).unwrap();
    git(&fixture.repo, &["commit", "--quiet", "-am", "fix the base"]);
    let green = git(&fixture.repo, &["rev-parse", "HEAD"]);
    let refresh = task::refresh_baseline_holds(&fixture.runtime, None).unwrap();
    assert_eq!(refresh.lifted, vec![fixture.task_id.clone()], "{refresh:?}");
    // The fixture has no PR route, so admission still withholds it for that.
    assert_ne!(
        readiness(&fixture)["reason"],
        "baseline_red_hold",
        "a base where the check passes lifts the hold"
    );
    let previous = orbit_core::app::run::show_job_run(&fixture.runtime, &run_id).unwrap();
    let next = orbit_core::test_support::EngineHost::new(&fixture.runtime)
        .insert_job_run("task_pr_pipeline", 1, Utc::now(), previous.input, None)
        .unwrap();
    orbit_core::test_support::EngineHost::new(&fixture.runtime)
        .apply_task_automation_update(
            &fixture.task_id,
            orbit_engine::TaskAutomationUpdate {
                status: Some(TaskStatus::InProgress),
                job_run_id: Some(next.run_id.clone()),
                ..Default::default()
            },
        )
        .unwrap();
    fixture.input["job_run_id"] = json!(next.run_id);
    git(&fixture.repo, &["checkout", "--quiet", "--detach", &green]);
    let resumed = execute_deterministic_action(
        &orbit_core::test_support::EngineHost::new(&fixture.runtime),
        "candidate_resume",
        &json!({}),
        &json!({
            "job_run_id": next.run_id,
            "task_ids": [fixture.task_id],
            "workspace_path": fixture.input["workspace_path"],
            "base_sha": green,
            "prior_job_run_id": run_id,
        }),
        false,
        &HashMap::new(),
        None,
    )
    .unwrap();
    assert_eq!(resumed["outcome"], "resumed_carried", "{resumed}");
    assert_eq!(resumed["implement"], false, "no implementation step runs");
    assert_eq!(resumed["source_sha"], candidate.as_str());
    git(&fixture.repo, &["add", "-A"]);
    git(
        &fixture.repo,
        &["commit", "--quiet", "-m", "resumed candidate"],
    );

    // The carried outcome is not evidence; the final gate still judges the
    // committed candidate on the green base before the fresh review.
    git(
        &fixture.repo,
        &["checkout", "--quiet", "-b", "resumed-final"],
    );
    let validated = execute_deterministic_action(
        &orbit_core::test_support::EngineHost::new(&fixture.runtime),
        "candidate_validate",
        &json!({}),
        &json!({
            "job_run_id": next.run_id, "completed_task_ids": [fixture.task_id],
            "workspace_path": fixture.input["workspace_path"],
            "base_sha": green, "base_ref": "main",
        }),
        false,
        &HashMap::new(),
        None,
    )
    .unwrap();
    assert_eq!(
        validated["tested_head"],
        git(&fixture.repo, &["rev-parse", "HEAD"])
    );

    // A fresh review judges it on the green base.
    fixture.admit();
    assert_ne!(
        fixture.input["admission"]["attempt_id"], settled.attempt_id,
        "the held attempt is not reused"
    );
    assert_eq!(fixture.input["admission"]["base_sha"], green.as_str());
    fixture.put_report(&json!({
        "schema_version": 1,
        "attempt_id": fixture.input["admission"]["attempt_id"],
        "verdict": "accept", "summary": "Checked on the green base.", "findings": [],
        "validation": [{"id": "V1", "command": CHECK, "outcome": "passed", "role": "required"}],
    }));
    let passed = fixture.settle().unwrap();
    assert_eq!(passed["gate"], "passed", "{passed}");
    assert!(certificate(&fixture).baseline_red.is_empty());
}

fn a_failure_the_base_does_not_explain_is_never_held() {
    // The candidate fails beyond the base: its own failure stands.
    let mut superset = fixture(RED, "after, regressed\n");
    let failure = settle_claim(&mut superset, CHECK, &["check.sh"]);
    assert!(!is_baseline_red_failure(None, Some(&failure)), "{failure}");
    let settled = certificate(&superset);
    assert_eq!(settled.verdict, ReviewVerdict::Reject);
    assert!(settled.baseline_red.is_empty());
    assert!(
        settled.known_red.is_empty(),
        "[ORB-15546] an added failure is never known red"
    );
    assert!(
        settled
            .escalation
            .as_deref()
            .is_some_and(|reason| reason.contains("baseline_exceeded")
                && reason.contains("suite::regressed")),
        "{:?}",
        settled.escalation
    );

    // [ORB-15122] The candidate fails on the host and the base passes: the
    // failure is the candidate's own, so the review settles reject naming
    // the command.
    let mut contradicted = fixture(GREEN_ON_BASE, "after\n");
    let failure = settle_claim(&mut contradicted, CHECK, &["check.sh"]);
    assert!(!is_baseline_red_failure(None, Some(&failure)), "{failure}");
    let settled = certificate(&contradicted);
    assert_eq!(settled.verdict, ReviewVerdict::Reject);
    assert!(settled.baseline_red.is_empty());
    assert!(settled.host_overrides.is_empty());
    assert!(
        settled.escalation.as_deref().is_some_and(|reason| {
            reason.contains("baseline_refuted")
                && reason.contains(&format!("`{CHECK}`"))
                && !reason.contains("baseline_claim_refused")
        }),
        "{:?}",
        settled.escalation
    );

    // A failure inside the candidate's scope is its own, whatever the base.
    let mut in_scope = fixture(RED, "after\n");
    settle_claim(&mut in_scope, CHECK, &["candidate.txt"]);
    let settled = certificate(&in_scope);
    assert_eq!(settled.verdict, ReviewVerdict::Incomplete);
    assert!(settled.baseline_red.is_empty());

    // A command the host does not trust is refused without running it on
    // the host.
    let mut untrusted = fixture(RED, "after\n");
    settle_claim(&mut untrusted, "sh untrusted.sh", &["untrusted.sh"]);
    let settled = certificate(&untrusted);
    assert_eq!(settled.verdict, ReviewVerdict::Incomplete);
    assert!(settled.baseline_red.is_empty());
    assert!(
        !untrusted.repo.join(".orbit/tmp/untrusted-ran").exists(),
        "settlement never runs reviewer-authored command text"
    );
    for fixture in [&superset, &contradicted, &in_scope, &untrusted] {
        assert_eq!(
            task::get_task(fixture.runtime.stored(), &fixture.task_id)
                .unwrap()
                .status,
            TaskStatus::InProgress,
            "no hold is recorded"
        );
    }
}

/// A task held for [`CHECK`] failing on `main`, recorded by the real failure
/// handoff, and assessed so admission reaches the red-base check.
pub(super) fn held_on_red_base() -> (Fixture, BaselineRedHold) {
    let fixture = fixture(RED, "after\n");
    let run_id = fixture.input["job_run_id"].as_str().unwrap().to_string();
    let hold = BaselineRedHold {
        base_ref: "main".into(),
        base_sha: git(&fixture.repo, &["rev-parse", "main"]),
        command: CHECK.into(),
        run_id: run_id.clone(),
        selection: None,
        failures: Default::default(),
    };
    let handoff = execute_deterministic_action(
        &orbit_core::test_support::EngineHost::new(&fixture.runtime),
        "pr_failure_handoff",
        &json!({}),
        &json!({
            "failed_step_id": "validate",
            "error_code": "deterministic_action_refused",
            "error_message": hold.text("required validation 'sh check.sh' fails on the base too"),
            "run_id": run_id,
            "job_input": {"task_ids": [fixture.task_id]},
            "pipeline": {"worktree": {
                "job_run_id": run_id, "workspace_path": fixture.input["workspace_path"],
            }},
        }),
        false,
        &HashMap::new(),
        None,
    )
    .unwrap();
    assert_eq!(handoff["decision"], "held_baseline_red", "{handoff}");
    task::update_task_with_identity(
        &fixture.runtime,
        &fixture.task_id,
        TaskUpdateParams {
            complexity: Some(TaskComplexity::Low),
            ..Default::default()
        },
        Some("codex".into()),
        None,
    )
    .unwrap();
    (fixture, hold)
}

/// [ORB-14739] A held task whose base tip moved to a commit where the check
/// would run for minutes does not block the readiness explanation or the
/// drain's backlog snapshot: both read the hold's recorded verdict and never
/// run the command. Only a refresh run the owner's clock dispatches does.
fn a_moved_base_never_runs_the_check_inside_a_snapshot() {
    let (fixture, hold) = held_on_red_base();

    // The base moves to a check that marks it ran, then outlasts the test.
    let marker = fixture.repo.parent().unwrap().join("base-check-ran");
    git(&fixture.repo, &["checkout", "--quiet", "main"]);
    std::fs::write(
        fixture.repo.join("check.sh"),
        format!(
            "#!/bin/sh\ntouch '{}'\nsleep 120\nexit 0\n",
            marker.display()
        ),
    )
    .unwrap();
    git(
        &fixture.repo,
        &["commit", "--quiet", "-am", "slow base check"],
    );
    git(&fixture.repo, &["checkout", "--quiet", "candidate"]);

    let started = std::time::Instant::now();
    let entry = readiness(&fixture);
    let backlog = orbit_core::test_support::EngineHost::new(&fixture.runtime)
        .run_deterministic(
            "list_backlog_tasks",
            &json!({}),
            &json!({}),
            Default::default(),
        )
        .unwrap();
    let elapsed = started.elapsed();
    assert!(
        elapsed < std::time::Duration::from_secs(60),
        "the snapshots waited {elapsed:?} on the base check"
    );
    assert!(!marker.exists(), "a snapshot ran the required command");
    assert_eq!(entry["reason"], "baseline_red_hold", "{entry}");
    assert!(
        entry["detail"]
            .as_str()
            .is_some_and(|detail| detail.contains(&hold.base_sha)),
        "with no verdict yet the recorded hold stands: {entry}"
    );
    assert!(
        backlog["excluded"].as_array().is_some_and(|excluded| {
            excluded.iter().any(|row| {
                row["id"] == fixture.task_id.as_str() && row["reason"] == "baseline_red_hold"
            })
        }),
        "{backlog}"
    );

    // A tick whose budget is already spent reads no hold, so it neither
    // checks one nor dispatches a refresh run.
    let refresh =
        task::run_baseline_hold_tick(&fixture.runtime, std::time::Instant::now()).unwrap();
    assert_eq!(
        refresh,
        orbit_core::app::task::BaselineHoldRefresh::default()
    );
    assert!(!marker.exists(), "an expired tick ran the required command");
}

/// An accepting report that files a failed `command` as a diagnostic, its
/// sources outside the candidate's scope.
fn diagnostic_report(fixture: &Fixture, command: &str, sources: &[&str]) -> Value {
    json!({
        "schema_version": 1,
        "attempt_id": fixture.input["admission"]["attempt_id"],
        "verdict": "accept",
        "summary": "The candidate is sound; a wider check failed elsewhere.",
        "findings": [],
        "validation": [
            {"id": "V1", "command": "fixture check", "outcome": "passed", "role": "required"},
            {
                "command": command, "outcome": "failed", "role": "diagnostic",
                "note": "Fails only in files the candidate does not touch.",
                "sources": sources,
            },
        ],
    })
}

/// [ORB-14684] The incident shape through the real settlement: a check the
/// owner lists in `review.baseline_commands`, filed as a failed diagnostic on
/// the reviewer's own out-of-scope sources, never settles as a pass. It
/// needs a passing record or a baseline claim settlement reproduces, and the
/// certificate records the trusted list its consumers judge it by. An
/// unlisted command's failure stays an honest diagnostic.
fn a_listed_check_filed_as_a_failed_diagnostic_settles_incomplete() {
    let mut listed = fixture(RED, "after\n");
    listed.admit();
    listed.put_report(&diagnostic_report(&listed, CHECK, &["check.sh"]));
    let failure = listed
        .settle()
        .expect_err("a trusted gate's failure is never a pass")
        .to_string();
    assert!(!is_baseline_red_failure(None, Some(&failure)), "{failure}");
    let settled = certificate(&listed);
    assert_eq!(settled.verdict, ReviewVerdict::Incomplete);
    assert!(!settled.validation_complete);
    assert_eq!(settled.baseline_commands, vec![CHECK.to_string()]);
    let escalation = settled.escalation.unwrap_or_default();
    assert!(
        escalation.contains(&format!("`{CHECK}`"))
            && escalation.contains("cannot be recorded as diagnostic")
            && escalation.contains("passing record or a baseline claim"),
        "the reason names the command and what a trusted gate needs: {escalation}"
    );

    let mut unlisted = fixture(RED, "after\n");
    unlisted.admit();
    unlisted.put_report(&diagnostic_report(
        &unlisted,
        "sh untrusted.sh",
        &["untrusted.sh"],
    ));
    let passed = unlisted.settle().unwrap();
    assert_eq!(passed["gate"], "passed", "{passed}");
    assert!(certificate(&unlisted).validation_complete);
}

/// [ORB-14684] A baseline claim naming a base other than the one the review
/// pinned is refused before anything runs, and the review settles
/// `incomplete`.
fn a_baseline_claim_on_another_base_is_refused() {
    let mut fixture = fixture(RED, "after\n");
    fixture.admit();
    let mut report = claim_report(&fixture, CHECK, &["check.sh"]);
    report["validation"][0]["baseline"]["base_commit"] =
        json!("0000000000000000000000000000000000000000");
    fixture.put_report(&report);
    let failure = fixture
        .settle()
        .expect_err("a failed required check never passes")
        .to_string();
    assert!(!is_baseline_red_failure(None, Some(&failure)), "{failure}");
    let settled = certificate(&fixture);
    assert_eq!(settled.verdict, ReviewVerdict::Incomplete);
    assert!(settled.baseline_red.is_empty());
    assert!(
        settled.escalation.as_deref().is_some_and(|reason| {
            reason.contains("baseline_claim_refused")
                && reason.contains("but the review pinned base")
        }),
        "{:?}",
        settled.escalation
    );
}

/// A check that, like `make ci-test-affected`, selects what to test from the
/// candidate's diff against `main` and reports its selection and executed-test
/// count in `ORBIT_VALIDATION_SUMMARY` [ORB-15131]. On `main` itself the diff
/// is empty, so it tests nothing and passes. With `honours_selection` it
/// tests the selection `ORBIT_VALIDATION_SELECTION` hands it instead. A run
/// that tests `suite` prints `failure` ([`FAILS_TEST`] or [`FAILS_BUILD`])
/// and fails wherever `fails_where` matches `candidate.txt` (`.` matches
/// everywhere).
fn affected_check(honours_selection: bool, fails_where: &str, failure: &str) -> String {
    format!(
        "#!/bin/sh\n\
         if [ -n \"$ORBIT_VALIDATION_SELECTION\" ] && {honours}; then selection=\"$ORBIT_VALIDATION_SELECTION\"\n\
         elif git diff --quiet main -- candidate.txt; then selection='{{\"packages\":[]}}'\n\
         else selection='{{\"packages\":[\"suite\"]}}'; fi\n\
         case \"$selection\" in *suite*) tests=1 ;; *) tests=0 ;; esac\n\
         printf '{{\"schema_version\":1,\"selection\":%s,\"executed_tests\":[\"suite::broken\"],\"tests_run\":%s}}' \"$selection\" \"$tests\" > \"$ORBIT_VALIDATION_SUMMARY\"\n\
         [ \"$tests\" = 0 ] && exit 0\n\
         if grep -q '{fails_where}' candidate.txt; then {failure}; exit 1; fi\n\
         exit 0\n",
        honours = if honours_selection { "true" } else { "false" },
    )
}

/// [`affected_check`] failing the test `suite::broken`.
const FAILS_TEST: &str = "echo 'test suite::broken ... FAILED'";

/// [`affected_check`] failing to build [`BUILD_FAILURE`], which names no
/// test.
const FAILS_BUILD: &str = "echo 'error: suite::broken does not build'; echo '  --> src/lib.rs:1:1'";

/// [ORB-15131] A diff-selecting check that tests nothing on the base cannot
/// refute a reviewer's red-base claim: its base run is not comparable, and
/// the review settles `incomplete` naming that, not `baseline_claim_refused`.
/// Handed the candidate's selection, a base that genuinely passes it does
/// refute the claim.
fn a_base_run_that_tests_nothing_neither_refutes_nor_confirms_a_claim() {
    // The base selects nothing of its own and passes without a test.
    let mut empty = fixture(&affected_check(false, "after", FAILS_TEST), "after\n");
    let failure = settle_claim(&mut empty, CHECK, &["check.sh"]);
    assert!(!is_baseline_red_failure(None, Some(&failure)), "{failure}");
    let settled = certificate(&empty);
    assert_eq!(settled.verdict, ReviewVerdict::Incomplete, "fail-closed");
    assert!(settled.baseline_red.is_empty());
    let escalation = settled.escalation.unwrap_or_default();
    assert!(
        escalation.contains("baseline_not_comparable")
            && !escalation.contains("baseline_claim_refused"),
        "the diagnostic names the non-comparable base run: {escalation}"
    );

    // The base tests the candidate's selection and passes it: refuted, and
    // the candidate's failure is its own [ORB-15122].
    let mut refuted = fixture(&affected_check(true, "after", FAILS_TEST), "after\n");
    let failure = settle_claim(&mut refuted, CHECK, &["check.sh"]);
    assert!(!is_baseline_red_failure(None, Some(&failure)), "{failure}");
    let settled = certificate(&refuted);
    assert_eq!(settled.verdict, ReviewVerdict::Reject);
    let escalation = settled.escalation.unwrap_or_default();
    assert!(
        escalation.contains("baseline_refuted")
            && escalation.contains("passes")
            && !escalation.contains("baseline_not_comparable"),
        "{escalation}"
    );
}

/// A gate that, like `make ci-test-affected`, reports the selection it ran
/// and honours a handed one, including `failing_tests`. It fails
/// `suite::broken` everywhere and logs `full` or `replay` for each run to
/// [`CHECK_RUNS_LOG`] in the Git common directory.
const REPLAYING_GATE: &str = "#!/bin/sh\n\
    log=\"$(git rev-parse --path-format=absolute --git-common-dir)/check-runs.log\"\n\
    selection=\"$ORBIT_VALIDATION_SELECTION\"\n\
    [ -n \"$selection\" ] || selection='{\"packages\":[\"suite\"]}'\n\
    case \"$selection\" in *failing_tests*) echo replay >> \"$log\" ;; *) echo full >> \"$log\" ;; esac\n\
    printf '{\"schema_version\":1,\"selection\":%s,\"executed_tests\":[\"suite::broken\"],\"tests_run\":1}' \"$selection\" > \"$ORBIT_VALIDATION_SUMMARY\"\n\
    echo 'test suite::broken ... FAILED'\n\
    exit 1\n";

const CHECK_RUNS_LOG: &str = "check-runs.log";

/// [ORB-15590] A genuine signal stops the host's candidate after it reports
/// its selection and a shared failed test. The complete base could reproduce
/// that test, but its replay cannot establish what the stopped run never did.
fn a_supervisor_stopped_candidate_never_settles_accept_through_a_base_replay() -> Outcome {
    // Exec keeps the signalled shell as the supervised child, so the signal
    // is recorded by the executor rather than converted to shell exit 143.
    let command = "exec sh check.sh";
    let check = REPLAYING_GATE.replace(
        "exit 1\n",
        "if grep -q after candidate.txt; then kill -TERM $$; fi\nexit 1\n",
    );
    let mut fixture = with_checks(
        Fixture::new_with_config(&[], "baseline_commands = [\"exec sh check.sh\"]\n"),
        &check,
        "after\n",
    );
    let failure = settle_claim(&mut fixture, command, &["check.sh"]);
    assert!(!is_baseline_red_failure(None, Some(&failure)), "{failure}");
    let settled = certificate(&fixture);
    assert_eq!(
        settled.verdict,
        ReviewVerdict::Incomplete,
        "[ORB-15590] incomplete candidate coverage cannot approve a review"
    );
    assert!(settled.baseline_red.is_empty());
    assert!(settled.known_red.is_empty());
    assert_eq!(settled.validation[0].outcome, ValidationOutcome::Failed);
    assert!(settled.host_overrides.is_empty());
    let escalation = settled.escalation.unwrap_or_default();
    assert!(
        escalation.contains("process terminated with signal:"),
        "the supervisor stop remains visible: {escalation}"
    );
    let runs = std::fs::read_to_string(fixture.repo.join(".git").join(CHECK_RUNS_LOG)).unwrap();
    assert_eq!(
        runs.lines().collect::<Vec<_>>(),
        ["full"],
        "partial candidate failures never cause a base replay"
    );
    let evidence: Value = serde_json::from_slice(
        &task::get_task_artifact(
            fixture.runtime.stored(),
            &fixture.task_id,
            REVIEW_BASELINE_ARTIFACT,
        )
        .unwrap()
        .unwrap()
        .content,
    )
    .unwrap();
    let check = &evidence["checks"][0];
    assert_eq!(check["decision"], "refused", "{check}");
    assert_eq!(check["base_replay"], Value::Null, "{check}");
    assert_eq!(check["base"], Value::Null, "{check}");
    assert_eq!(check["candidate"]["timed_out"], false, "{check}");
    assert_eq!(check["cut"], Value::Null, "{check}");
    assert_eq!(
        check["candidate"]["summary"]["selection"],
        json!({"packages": ["suite"]}),
        "{check}"
    );
    assert!(
        task::get_task_history(fixture.runtime.stored(), &fixture.task_id)
            .unwrap()
            .iter()
            .all(|entry| entry.event != KNOWN_RED_VALIDATION_EVENT),
        "[ORB-15590] a stopped candidate never records known-red acceptance"
    );
    Outcome::Passed
}

/// [ORB-15328] A failing gate whose failures the base shares settles with
/// them attributed to the base by replaying only the failing tests there: the
/// full selection runs once, on the candidate, and settlement records the
/// replay path. [ORB-15546] The replayed tests all fail on the base, so they
/// are known red and the review settles accept.
fn a_shared_gate_failure_is_attributed_by_replaying_only_the_failing_tests() -> Outcome {
    let mut fixture = fixture(REPLAYING_GATE, "after\n");
    fixture.admit();
    fixture.put_report(&claim_report(&fixture, CHECK, &["check.sh"]));
    let passed = fixture.settle().expect("known red continues");
    assert_eq!(passed["gate"], "passed", "{passed}");
    let settled = certificate(&fixture);
    assert!(settled.baseline_red.is_empty());
    assert_eq!(
        settled.known_red[0].validation.failures.identities,
        ["test suite::broken"]
    );

    let common = fixture.repo.join(".git").canonicalize().unwrap();
    let runs = std::fs::read_to_string(common.join(CHECK_RUNS_LOG)).unwrap();
    assert_eq!(
        runs.lines().collect::<Vec<_>>(),
        ["full", "replay"],
        "the full selection ran only on the candidate"
    );
    let evidence: Value = serde_json::from_slice(
        &task::get_task_artifact(
            fixture.runtime.stored(),
            &fixture.task_id,
            REVIEW_BASELINE_ARTIFACT,
        )
        .unwrap()
        .unwrap()
        .content,
    )
    .unwrap();
    let check = &evidence["checks"][0];
    assert_eq!(check["decision"], "known_red", "{check}");
    assert_eq!(check["base_replay"], "failing_tests", "{check}");
    assert_eq!(check["cut"], Value::Null, "{check}");
    assert_eq!(
        check["base"]["summary"]["selection"],
        json!({"packages": ["suite"], "failing_tests": ["suite::broken"]}),
        "{check}"
    );
    Outcome::Passed
}

/// [ORB-15131] A hold confirmed for a diff-selecting check records the
/// candidate's selection, and a moved base lifts it only when that selection
/// passes there: a tip that tests nothing of its own keeps the task held. The
/// check fails to build, so the failure is held rather than known red.
fn a_selection_hold_lifts_only_on_a_tip_that_passes_the_selection() -> Outcome {
    let mut fixture = fixture(&affected_check(true, ".", FAILS_BUILD), "after\n");
    let failure = settle_claim(&mut fixture, CHECK, &["check.sh"]);
    let hold = BaselineRedHold::from_text(&failure).expect("the claim is confirmed and held");
    assert_eq!(hold.selection, Some(json!({"packages": ["suite"]})));

    let move_base = |check: &str, message: &str| {
        git(&fixture.repo, &["checkout", "--quiet", "main"]);
        std::fs::write(fixture.repo.join("check.sh"), check).unwrap();
        git(&fixture.repo, &["commit", "--quiet", "-am", message]);
        git(&fixture.repo, &["checkout", "--quiet", "candidate"]);
    };
    move_base(
        &affected_check(false, ".", FAILS_BUILD),
        "base stops honouring the selection",
    );
    match orbit_engine::baseline_hold_status(
        &orbit_core::test_support::EngineHost::new(&fixture.runtime),
        &fixture.repo,
        &hold,
    ) {
        orbit_engine::BaselineHoldStatus::Holding(reason) => {
            assert!(reason.contains("not comparable"), "{reason}");
        }
        lifted => panic!("a tip that tests nothing lifted the hold: {lifted:?}"),
    }
    move_base(
        &affected_check(true, "never", FAILS_BUILD),
        "base passes the selection",
    );
    assert!(
        matches!(
            orbit_engine::baseline_hold_status(
                &orbit_core::test_support::EngineHost::new(&fixture.runtime),
                &fixture.repo,
                &hold
            ),
            orbit_engine::BaselineHoldStatus::Lifted(_)
        ),
        "a tip that passes the held selection lifts the hold"
    );
    Outcome::Passed
}

fn a_deferred_host_pass_never_overrides_the_reviewers_failure() -> Outcome {
    let notice = orbit_exec::bwrap_deferral_notice(
        "runtime::sandbox_path",
        "the host cannot apply the sandbox",
    );
    let check = format!(
        "#!/bin/sh\n\
         i=0\n\
         while [ \"$i\" -lt 8000 ]; do\n\
           if [ \"$i\" -eq 4000 ]; then printf '%s\\n' '{notice}'; else printf '%040d\\n' 0; fi\n\
           i=$((i + 1))\n\
         done\n\
         printf '%s' '{{\"schema_version\":1,\"selection\":{{\"packages\":[]}},\"tests_run\":1}}' > \"$ORBIT_VALIDATION_SUMMARY\"\n\
         exit 0\n"
    );
    let mut fixture = fixture(&check, "after\n");
    let failure = settle_claim(&mut fixture, CHECK, &["check.sh"]);

    assert!(!is_baseline_red_failure(None, Some(&failure)), "{failure}");
    let settled = certificate(&fixture);
    assert_eq!(settled.verdict, ReviewVerdict::Incomplete, "fail-closed");
    assert!(!settled.validation_complete);
    assert!(settled.host_overrides.is_empty());
    assert_eq!(settled.validation[0].outcome, ValidationOutcome::Failed);
    let escalation = settled.escalation.as_deref().unwrap_or_default();
    assert!(
        escalation.contains("baseline_claim_refused") && escalation.contains(&notice),
        "the certificate retains the deferred-path reason: {escalation}"
    );

    let evidence: Value = serde_json::from_slice(
        &task::get_task_artifact(
            fixture.runtime.stored(),
            &fixture.task_id,
            REVIEW_BASELINE_ARTIFACT,
        )
        .unwrap()
        .expect("the candidate run is attached as baseline evidence")
        .content,
    )
    .unwrap();
    let check = &evidence["checks"][0];
    assert_eq!(check["decision"], "refused", "{evidence}");
    assert!(
        check["detail"]["reason"]
            .as_str()
            .unwrap()
            .contains("refused as self_skipped")
    );
    assert_eq!(
        check["candidate"]["passed"], true,
        "process exited successfully"
    );
    assert_eq!(check["candidate"]["summary"]["tests_run"], 1);
    assert_eq!(
        check["candidate"]["host_output_refusal"]["reason"],
        "self_skipped"
    );
    assert_eq!(check["candidate"]["host_output_refusal"]["detail"], notice);
    assert!(
        !check["candidate"]["output"]
            .as_str()
            .unwrap()
            .contains(&notice),
        "the notice falls in the omitted middle of the bounded output"
    );
    Outcome::Passed
}

/// A gated task whose check is the real `scripts/ci/ci-test-affected.py` over a
/// one-crate Cargo workspace, run by real cargo-nextest [ORB-15161]. The
/// crate's integration test is `test_body`; the candidate changes the crate so
/// the gate selects it. `None` when this host lacks cargo-nextest.
fn nextest_fixture(test_body: &str) -> Option<Fixture> {
    let nextest = std::process::Command::new("cargo")
        .args(["nextest", "--version"])
        .output();
    if !nextest.is_ok_and(|output| output.status.success()) {
        // The transport under test is nextest's; the gate falls back to
        // `cargo test` without it.
        return None;
    }
    // The validation environment is cleared, so hand the toolchain over.
    let toolchain = ["HOME", "RUSTUP_HOME", "CARGO_HOME", "RUSTUP_TOOLCHAIN"]
        .iter()
        .filter_map(|name| {
            let value = std::env::var(name).ok()?;
            Some(format!("{name}='{}' ", value.replace('\'', "'\\''")))
        })
        .collect::<String>();
    let check = format!(
        "#!/bin/sh\n\
         {toolchain}CI_TEST_BASE=main BUILD_BUDGET=env CARGO_NET_OFFLINE=true \\\n\
         CARGO_TARGET_DIR=\"$(git rev-parse --path-format=absolute --git-common-dir)/suite-target\" \\\n\
         exec python3 scripts/ci/ci-test-affected.py\n"
    );
    let fixture = fixture(&check, "after\n");
    let repo = &fixture.repo;
    git(repo, &["checkout", "--quiet", "main"]);
    let gate = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/ci/ci-test-affected.py");
    std::fs::create_dir_all(repo.join("scripts/ci")).unwrap();
    std::fs::copy(gate, repo.join("scripts/ci/ci-test-affected.py")).unwrap();
    std::fs::create_dir_all(repo.join("crates/suite/src")).unwrap();
    std::fs::create_dir_all(repo.join("crates/suite/tests")).unwrap();
    std::fs::write(
        repo.join("Cargo.toml"),
        "[workspace]\nresolver = \"2\"\nmembers = [\"crates/suite\"]\n",
    )
    .unwrap();
    std::fs::write(
        repo.join("crates/suite/Cargo.toml"),
        "[package]\nname = \"suite\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    std::fs::write(repo.join("crates/suite/src/lib.rs"), "// before\n").unwrap();
    std::fs::write(repo.join("crates/suite/tests/fixture.rs"), test_body).unwrap();
    std::fs::write(repo.join(".gitignore"), ".orbit/\nCargo.lock\n").unwrap();
    git(repo, &["add", "."]);
    git(
        repo,
        &["commit", "--quiet", "-m", "base adds the suite crate"],
    );
    git(repo, &["checkout", "--quiet", "candidate"]);
    git(repo, &["rebase", "--quiet", "main"]);
    std::fs::write(repo.join("crates/suite/src/lib.rs"), "// changed\n").unwrap();
    git(
        repo,
        &["commit", "--quiet", "-am", "candidate changes the suite"],
    );
    Some(fixture)
}

/// Report cargo-nextest as unavailable. `()` would become a pass and emit
/// `qa-scenario-pass` for a row whose assertions never ran.
fn unavailable_nextest() -> Outcome {
    Outcome::Unavailable("cargo-nextest is unavailable or its version probe failed".into())
}

/// [ORB-15161] A test that passes under nextest after printing the canonical
/// deferral notice is a self-skipped sandbox path. nextest captures a passing
/// test's output, so the gate must transport it for the host to judge: the
/// positive executed-test count never turns it into a host override.
/// Completion credit is earned only after those assertions. A missing
/// cargo-nextest probe reports the capability and takes no pass credit.
fn a_deferral_a_passing_nextest_test_printed_never_overrides_the_reviewers_failure() -> Outcome {
    let notice = orbit_exec::bwrap_deferral_notice(
        "runtime::sandbox_path",
        "the host cannot apply the sandbox",
    );
    let body = format!("#[test]\nfn sandboxed_path() {{ eprintln!({notice:?}); }}\n");
    let Some(mut fixture) = nextest_fixture(&body) else {
        return unavailable_nextest();
    };
    let failure = settle_claim(&mut fixture, CHECK, &["check.sh"]);

    assert!(!is_baseline_red_failure(None, Some(&failure)), "{failure}");
    let settled = certificate(&fixture);
    assert_eq!(settled.verdict, ReviewVerdict::Incomplete, "fail-closed");
    assert!(settled.host_overrides.is_empty());
    assert_eq!(settled.validation[0].outcome, ValidationOutcome::Failed);
    let escalation = settled.escalation.as_deref().unwrap_or_default();
    assert!(
        escalation.contains("baseline_claim_refused") && escalation.contains(&notice),
        "the certificate retains the deferred-path reason: {escalation}"
    );

    let evidence: Value = serde_json::from_slice(
        &task::get_task_artifact(
            fixture.runtime.stored(),
            &fixture.task_id,
            REVIEW_BASELINE_ARTIFACT,
        )
        .unwrap()
        .expect("the candidate run is attached as baseline evidence")
        .content,
    )
    .unwrap();
    let check = &evidence["checks"][0];
    assert_eq!(check["decision"], "refused", "{evidence}");
    assert_eq!(check["candidate"]["passed"], true, "{evidence}");
    assert_eq!(check["candidate"]["summary"]["tests_run"], 1, "{evidence}");
    assert_eq!(
        check["candidate"]["host_output_refusal"]["reason"], "self_skipped",
        "{evidence}"
    );
    assert_eq!(check["candidate"]["host_output_refusal"]["detail"], notice);
    Outcome::Passed
}

/// [ORB-15161] The same gate over a test that ran its path to the end still
/// lets the host's pass override the reviewer's failed outcome.
/// Completion credit is earned only after those assertions. A missing
/// cargo-nextest probe reports the capability and takes no pass credit.
fn a_fully_executed_passing_nextest_gate_still_permits_the_host_override() -> Outcome {
    let Some(mut fixture) =
        nextest_fixture("#[test]\nfn sandboxed_path() { assert_eq!(1 + 1, 2); }\n")
    else {
        return unavailable_nextest();
    };
    fixture.admit();
    fixture.put_report(&claim_report(&fixture, CHECK, &["check.sh"]));
    let passed = fixture
        .settle()
        .expect("the host's pass settles the review");
    assert_eq!(passed["gate"], "passed", "{passed}");

    let settled = certificate(&fixture);
    assert_eq!(settled.verdict, ReviewVerdict::Accept);
    assert_eq!(
        settled.host_overrides.len(),
        1,
        "{:?}",
        settled.host_overrides
    );
    assert_eq!(settled.host_overrides[0].tests_run, Some(1));
    Outcome::Passed
}

/// [ORB-15122] The before-landing trial's incident shape: the reviewer found
/// no defect, the trusted check failed only in its own environment, and it
/// claimed the base fails it too. The host passes the check on the final
/// candidate, so the review settles accept on the host's run, and the
/// certificate records that the reviewer's outcome was overridden.
fn a_check_the_host_passes_on_the_candidate_settles_accept_on_the_host_run() -> Outcome {
    let mut fixture = fixture(&affected_check(true, "never", FAILS_TEST), "after\n");
    let run_id = fixture.input["job_run_id"].as_str().unwrap().to_string();
    fixture.admit();
    fixture.put_report(&claim_report(&fixture, CHECK, &["check.sh"]));
    let passed = fixture
        .settle()
        .expect("the host's pass settles the review");
    assert_eq!(passed["gate"], "passed", "{passed}");

    let settled = certificate(&fixture);
    assert_eq!(settled.verdict, ReviewVerdict::Accept);
    assert!(settled.validation_complete);
    assert!(settled.baseline_red.is_empty());
    assert_eq!(
        settled.host_overrides,
        vec![HostCandidateOverride {
            command: CHECK.into(),
            record_id: Some("V1".into()),
            reviewer_outcome: ValidationOutcome::Failed,
            run_id,
            tests_run: Some(1),
            evidence_artifact: REVIEW_BASELINE_ARTIFACT.into(),
        }]
    );
    let record = &settled.validation[0];
    assert_eq!(record.outcome, ValidationOutcome::Passed);
    assert!(
        record
            .note
            .as_deref()
            .is_some_and(|note| note.contains("Host override")),
        "the record says the host's run replaced the reviewer's: {record:?}"
    );
    let evidence: Value = serde_json::from_slice(
        &task::get_task_artifact(
            fixture.runtime.stored(),
            &fixture.task_id,
            REVIEW_BASELINE_ARTIFACT,
        )
        .unwrap()
        .expect("the host's run is attached")
        .content,
    )
    .unwrap();
    let check = &evidence["checks"][0];
    assert_eq!(check["decision"], "candidate_passed", "{evidence}");
    assert_eq!(check["candidate"]["passed"], true, "{evidence}");
    Outcome::Passed
}

/// [ORB-15122] A host pass that executed no counted test shows nothing about
/// the disputed check (F2026-10-211), and a host pass never overrides an open
/// finding: both keep the review `incomplete`, with no override recorded.
fn a_host_pass_without_tests_or_under_an_open_finding_never_accepts() {
    // The candidate run selects nothing and passes without a test.
    let mut empty = fixture(NO_TESTS, "after\n");
    let failure = settle_claim(&mut empty, CHECK, &["check.sh"]);
    assert!(!is_baseline_red_failure(None, Some(&failure)), "{failure}");
    let settled = certificate(&empty);
    assert_eq!(settled.verdict, ReviewVerdict::Incomplete, "fail-closed");
    assert!(settled.host_overrides.is_empty());
    let escalation = settled.escalation.unwrap_or_default();
    assert!(
        escalation.contains("baseline_claim_refused")
            && escalation.contains("without executing a test"),
        "{escalation}"
    );

    // The check passes on the host, but the reviewer left a finding open.
    let mut open = fixture(GREEN, "after\n");
    open.admit();
    let mut report = claim_report(&open, CHECK, &["check.sh"]);
    report["findings"] = json!([{
        "id": "F1", "summary": "Wrong approach", "severity": "high", "disposition": "open",
    }]);
    open.put_report(&report);
    open.settle()
        .expect_err("an open finding is never accepted by a host run");
    let settled = certificate(&open);
    assert_ne!(settled.verdict, ReviewVerdict::Accept);
    assert!(!settled.verdict.passed());
    assert!(settled.host_overrides.is_empty());
    assert_eq!(settled.validation[0].outcome, ValidationOutcome::Failed);
    assert!(
        settled
            .escalation
            .as_deref()
            .is_some_and(|reason| reason.contains("a finding is still open")),
        "{:?}",
        settled.escalation
    );
}

/// [ORB-15546] What a known-red settlement leaves for `tests`: the step
/// output and the certificate name the failed command, the final candidate,
/// the pinned base, the settling run and the tests; the record keeps its
/// failed outcome and coverage re-derives the pass from the entry; the
/// baseline evidence and the task's history (which the pull request reads)
/// record the same.
fn assert_known_red(fixture: &Fixture, passed: &Value, tests: &[&str]) {
    assert_eq!(passed["gate"], "passed", "{passed}");
    let candidate = git(&fixture.repo, &["rev-parse", "HEAD"]);
    let expected = HostKnownRed {
        record_id: Some("V1".into()),
        validation: KnownRedValidation {
            command: CHECK.into(),
            base_sha: fixture.input["admission"]["base_sha"]
                .as_str()
                .unwrap()
                .into(),
            tested_head: candidate.clone(),
            run_id: fixture.input["job_run_id"].as_str().unwrap().into(),
            failures: BaselineRedFailures::new(tests.iter().map(|test| format!("test {test}")), ""),
        },
        evidence_artifact: REVIEW_BASELINE_ARTIFACT.into(),
    };
    assert_eq!(passed["known_red"], json!([expected]), "the step output");

    let settled = certificate(fixture);
    assert_eq!(settled.verdict, ReviewVerdict::Accept);
    assert!(settled.validation_complete);
    assert_eq!(settled.final_candidate.commit, candidate);
    assert!(settled.baseline_red.is_empty(), "not held");
    assert!(settled.host_overrides.is_empty(), "not a host pass");
    assert_eq!(settled.known_red, vec![expected.clone()]);
    let record = &settled.validation[0];
    assert_eq!(
        record.outcome,
        ValidationOutcome::Failed,
        "the failed check is never relabelled a pass"
    );
    assert!(
        record
            .note
            .as_deref()
            .is_some_and(|note| note.contains("Known red") && note.contains(&candidate)),
        "{record:?}"
    );
    assert_eq!(
        orbit_automation::review::certificate_acceptable(&settled),
        Ok(()),
        "coverage accepts the certificate on its own entry"
    );

    let evidence: Value = serde_json::from_slice(
        &task::get_task_artifact(
            fixture.runtime.stored(),
            &fixture.task_id,
            REVIEW_BASELINE_ARTIFACT,
        )
        .unwrap()
        .expect("the host's runs are attached")
        .content,
    )
    .unwrap();
    let check = &evidence["checks"][0];
    assert_eq!(check["decision"], "known_red", "{evidence}");
    assert_eq!(
        check["detail"]["failures"],
        json!(expected.validation.failures.identities),
        "{evidence}"
    );
    let recorded = task::get_task_history(fixture.runtime.stored(), &fixture.task_id)
        .unwrap()
        .into_iter()
        .filter(|entry| entry.event == KNOWN_RED_VALIDATION_EVENT)
        .map(|entry| match entry.decision {
            Some(TaskDecision::KnownRedValidation(known)) => {
                assert!(
                    entry
                        .note
                        .as_deref()
                        .is_some_and(|note| note.starts_with(&known.text(""))),
                    "the note still carries the record: {:?}",
                    entry.note
                );
                known
            }
            other => panic!("the known red is a typed decision: {other:?}"),
        })
        .collect::<Vec<_>>();
    assert_eq!(recorded, vec![expected.validation], "the task's history");
}

/// [ORB-15546] A trusted check that fails on the candidate only with tests
/// the pinned base fails too — the same tests, or some of them — passed
/// delivery's known-red rule, and review settlement applies it as well: the
/// review settles accept before the PR and before landing, instead of holding
/// the candidate for a green base.
fn a_check_failing_only_tests_the_base_fails_continues_as_known_red() {
    for (case, check, candidate, tests) in [
        ("equal", RED, "after\n", &["suite::broken"][..]),
        (
            "subset",
            RED_SUBSET,
            "after, mended\n",
            &["suite::flaky"][..],
        ),
    ] {
        let mut fixture = fixture(check, candidate);
        fixture.admit();
        fixture.put_report(&claim_report(&fixture, CHECK, &["check.sh"]));
        let passed = fixture
            .settle()
            .unwrap_or_else(|error| panic!("{case}: {error}"));
        assert_known_red(&fixture, &passed, tests);
        assert_eq!(
            task::get_task(fixture.runtime.stored(), &fixture.task_id)
                .unwrap()
                .status,
            TaskStatus::InProgress,
            "{case}: neither held nor blocked"
        );
    }

    let mut landing = with_checks(
        Fixture::before_landing_with_config(BASELINE_COMMANDS),
        RED,
        "after\n",
    );
    published(&landing);
    landing.input["before_landing"] = json!(true);
    landing.admit();
    assert_eq!(landing.input["admission"]["timing"], "before-landing");
    landing.put_report(&claim_report(&landing, CHECK, &["check.sh"]));
    let passed = landing.settle().expect("the landing review approves");
    assert_known_red(&landing, &passed, &["suite::broken"]);
    assert_eq!(
        task::get_task(landing.runtime.stored(), &landing.task_id)
            .unwrap()
            .status,
        TaskStatus::Review,
        "the published PR's task stays in review"
    );
}

/// Seed the durable state left by interruption after certificate recording
/// and one history write. Settlement must finish the second write once.
fn settlement_replay_reconciles_missing_known_red_history_scenario() {
    let mut fixture = with_checks(
        Fixture::new_with_config(
            &[],
            "baseline_commands = [\"sh check.sh\", \"sh ./check.sh\"]\n",
        ),
        RED,
        "after\n",
    );
    fixture.admit();
    fixture.put_report(&claim_report(&fixture, CHECK, &["check.sh"]));
    fixture.settle().unwrap();
    let mut recorded = certificate(&fixture);
    let existing = task::get_task_history(fixture.runtime.stored(), &fixture.task_id)
        .unwrap()
        .into_iter()
        .find(|entry| entry.event == KNOWN_RED_VALIDATION_EVENT)
        .unwrap();
    let mut missing = recorded.known_red[0].clone();
    missing.record_id = Some("V2".into());
    missing.validation.command = "sh ./check.sh".into();
    recorded.known_red.push(missing.clone());
    let mut validation = recorded.validation[0].clone();
    validation.id = Some("V2".into());
    validation.command = missing.validation.command.clone();
    recorded.validation.push(validation);
    // The certificate is the replay checkpoint. Seed the second verified
    // check there without its history entry, as an interrupted settle leaves it.
    let connection =
        rusqlite::Connection::open(fixture.runtime.base().global_root().join("orbit.db")).unwrap();
    assert_eq!(
        connection
            .execute(
                "UPDATE review_certificates SET certificate_json=?1 WHERE attempt_id=?2",
                rusqlite::params![
                    serde_json::to_string(&recorded).unwrap(),
                    recorded.attempt_id
                ],
            )
            .unwrap(),
        1
    );
    for _ in 0..2 {
        let passed = fixture
            .settle()
            .expect("settlement resumes from the certificate");
        assert_eq!(passed["known_red"], json!(recorded.known_red));
        let history = task::get_task_history(fixture.runtime.stored(), &fixture.task_id).unwrap();
        let entries = history
            .into_iter()
            .filter(|entry| entry.event == KNOWN_RED_VALIDATION_EVENT)
            .collect::<Vec<_>>();
        assert_eq!(entries.len(), 2, "each decision is recorded exactly once");
        assert_eq!(
            entries[0], existing,
            "the original history entry is untouched"
        );
        assert_eq!(
            entries[1].decision,
            Some(TaskDecision::KnownRedValidation(missing.validation.clone()))
        );
    }
}

/// [ORB-15630] A reviewer that ran the registered check with leading
/// environment assignments claims that check: the claim is admitted as the
/// registered command, settlement reruns the registered text rather than the
/// reviewer's, and the known-red failure continues.
fn an_env_prefixed_claim_on_a_registered_check_is_that_check() {
    let mut fixture = fixture(RED, "after\n");
    fixture.admit();
    let prefixed = format!("CI_TEST_BASE=main TMPDIR=\"$PWD/.orbit/tmp\" {CHECK}");
    fixture.put_report(&claim_report(&fixture, &prefixed, &["check.sh"]));
    let passed = fixture
        .settle()
        .expect("the env-prefixed claim is the registered check's");
    assert_known_red(&fixture, &passed, &["suite::broken"]);
    assert_eq!(certificate(&fixture).validation[0].command, prefixed);
}

/// [ORB-15546] Failures shaped like known red that the host cannot vouch
/// for keep their refusal: a failing run that also deferred a sandbox-confined
/// path is held; matching identity-less diagnostics also hold, while empty
/// output leaves the comparison unconfirmed and the review incomplete.
/// An open finding or external evidence still owed
/// keeps the review from settling. None records a known-red entry.
fn a_known_red_shaped_failure_the_host_cannot_vouch_for_still_refuses() {
    let notice = orbit_exec::bwrap_deferral_notice(
        "runtime::sandbox_path",
        "the host cannot apply the sandbox",
    );
    let deferred = format!(
        "#!/bin/sh\nprintf '%s\\n' '{notice}'\necho 'test suite::broken ... FAILED'\nexit 1\n"
    );
    let mut sandbox_gap = fixture(&deferred, "after\n");
    let failure = settle_claim(&mut sandbox_gap, CHECK, &["check.sh"]);
    assert!(is_baseline_red_failure(None, Some(&failure)), "{failure}");

    let mut unnamed = fixture("#!/bin/sh\necho 'the suite is red'\nexit 1\n", "after\n");
    unnamed.admit();
    let mut report = claim_report(&unnamed, CHECK, &["check.sh"]);
    report["validation"][0]["baseline"]["failures"] = json!([]);
    unnamed.put_report(&report);
    let failure = unnamed
        .settle()
        .expect_err("matching diagnostics hold the review without known-red continuation")
        .to_string();
    assert!(is_baseline_red_failure(None, Some(&failure)), "{failure}");
    let hold = BaselineRedHold::from_text(&failure).expect("the refusal carries its hold");
    let settled = certificate(&unnamed);
    assert_eq!(settled.verdict, ReviewVerdict::Reject);
    assert!(!settled.validation_complete);
    assert_eq!(settled.baseline_red, vec![hold.clone()]);
    let evidence: Value = serde_json::from_slice(
        &task::get_task_artifact(
            unnamed.runtime.stored(),
            &unnamed.task_id,
            REVIEW_BASELINE_ARTIFACT,
        )
        .unwrap()
        .expect("the diagnostic comparison preserves both runs")
        .content,
    )
    .unwrap();
    let check = &evidence["checks"][0];
    assert_eq!(check["decision"], "confirmed", "{evidence}");
    for run in ["candidate", "base"] {
        assert_eq!(check[run]["exit_code"], 1, "{run}: {evidence}");
        assert_eq!(check[run]["failures"], json!([]), "{run}: {evidence}");
        let fingerprint = check[run]["diagnostic_fingerprint"]
            .as_str()
            .expect("complete diagnostics have a fingerprint");
        assert_eq!(hold.failures.identities, vec![fingerprint]);
    }

    let mut silent = fixture("#!/bin/sh\nexit 1\n", "after\n");
    silent.admit();
    let mut report = claim_report(&silent, CHECK, &["check.sh"]);
    report["validation"][0]["baseline"]["failures"] = json!([]);
    silent.put_report(&report);
    let failure = silent
        .settle()
        .expect_err("empty output cannot confirm the reviewer's baseline claim")
        .to_string();
    assert!(!is_baseline_red_failure(None, Some(&failure)), "{failure}");
    let settled = certificate(&silent);
    assert_eq!(settled.verdict, ReviewVerdict::Incomplete);
    assert!(!settled.validation_complete);
    assert!(settled.baseline_red.is_empty());

    let mut open = fixture(RED, "after\n");
    open.admit();
    let mut report = claim_report(&open, CHECK, &["check.sh"]);
    report["findings"] = json!([{
        "id": "F1", "summary": "Wrong approach", "severity": "high", "disposition": "open",
    }]);
    open.put_report(&report);
    let failure = open
        .settle()
        .expect_err("an open finding is never accepted")
        .to_string();
    assert!(!is_baseline_red_failure(None, Some(&failure)), "{failure}");

    let mut owed = fixture(RED, "after\n");
    owed.admit();
    let mut report = claim_report(&owed, CHECK, &["check.sh"]);
    report["validation"].as_array_mut().unwrap().push(
        json!({"id": "V2", "command": "sh codeql.sh", "outcome": "not_run", "role": "required"}),
    );
    report["external_evidence"] = json!([{
        "kind": "codeql", "name": "Rust CodeQL (Linux)", "command": "sh codeql.sh",
        "artifact": "evidence/codeql.json",
    }]);
    owed.put_report(&report);
    let failure = owed
        .settle()
        .expect_err("evidence still owed keeps the review open")
        .to_string();
    assert!(!is_baseline_red_failure(None, Some(&failure)), "{failure}");

    for (case, fixture) in [
        ("sandbox gap", &sandbox_gap),
        ("no failure named", &unnamed),
        ("empty output", &silent),
        ("open finding", &open),
        ("evidence owed", &owed),
    ] {
        let settled = certificate(fixture);
        assert!(!settled.verdict.passed(), "{case}: {:?}", settled.verdict);
        assert!(
            settled.known_red.is_empty(),
            "{case}: {:?}",
            settled.known_red
        );
        assert_eq!(
            settled.validation[0].outcome,
            ValidationOutcome::Failed,
            "{case}"
        );
        assert!(
            task::get_task_history(fixture.runtime.stored(), &fixture.task_id)
                .unwrap()
                .iter()
                .all(|entry| entry.event != KNOWN_RED_VALIDATION_EVENT),
            "{case}: nothing is recorded as known red"
        );
    }
}

// Related boundary scenarios share the isolated table fixture.
crate::scenario_table!(
    a_check_failing_identically_on_the_pinned_base_holds_the_kept_candidate_scenarios,
    a_check_failing_identically_on_the_pinned_base_holds_the_kept_candidate,
    a_failure_the_base_does_not_explain_is_never_held,
    a_moved_base_never_runs_the_check_inside_a_snapshot,
    a_listed_check_filed_as_a_failed_diagnostic_settles_incomplete,
    a_baseline_claim_on_another_base_is_refused,
    a_base_run_that_tests_nothing_neither_refutes_nor_confirms_a_claim
);

// Every row returns `Outcome`. A unit return becomes pass credit, so the two
// nextest rows would be marked complete when their probe never reached an
// assertion. `Passed` is reported only after the row function returns.
crate::scenario_table!(
    a_supervisor_stopped_candidate_never_settles_accept_through_a_base_replay_scenarios,
    a_supervisor_stopped_candidate_never_settles_accept_through_a_base_replay,
    a_shared_gate_failure_is_attributed_by_replaying_only_the_failing_tests,
    a_selection_hold_lifts_only_on_a_tip_that_passes_the_selection,
    a_deferred_host_pass_never_overrides_the_reviewers_failure,
    a_deferral_a_passing_nextest_test_printed_never_overrides_the_reviewers_failure,
    a_fully_executed_passing_nextest_gate_still_permits_the_host_override,
    a_check_the_host_passes_on_the_candidate_settles_accept_on_the_host_run
);

/// Scenario-runner row selector (`scenarios::ROW`). One selected row reports
/// its own outcome and does not run the rest of the table.
const SCENARIO_ROW_ENV: &str = "ORBIT_RUNTIME_SCENARIO_ROW";

const NEXTEST_ROWS: [&str; 2] = [
    "a_deferral_a_passing_nextest_test_printed_never_overrides_the_reviewers_failure",
    "a_fully_executed_passing_nextest_gate_still_permits_the_host_override",
];

const NEXTEST_TABLE: &str =
    "a_supervisor_stopped_candidate_never_settles_accept_through_a_base_replay_scenarios";

/// A host without cargo-nextest must not receive completion credit for either
/// nextest row. The version probe fails closed to `Outcome::Unavailable`, the
/// table prints `SKIP`, and the QA command boundary does not treat the rows
/// as executed.
#[test]
fn unavailable_nextest_rows_report_the_capability_and_take_no_pass_credit() {
    let shim = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir())
        .expect("cargo shim directory");
    let cargo_shim = shim.path().join("cargo");
    std::fs::write(&cargo_shim, "#!/bin/sh\nexit 1\n").expect("write cargo shim");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&cargo_shim, std::fs::Permissions::from_mode(0o755))
            .expect("mark cargo shim executable");
    }
    let path = std::env::join_paths(std::iter::once(shim.path().to_path_buf()).chain(
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()),
    ))
    .expect("prepend the cargo shim to PATH");
    let module = module_path!().split_once("::").expect("test module").1;
    let table = format!("{module}::{NEXTEST_TABLE}");
    let logs = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir())
        .expect("nextest row child logs");
    let mut combined_stdout = String::new();
    let mut combined_stderr = String::new();
    for row in NEXTEST_ROWS {
        let mut command =
            std::process::Command::new(std::env::current_exe().expect("test executable"));
        command
            .args(["--exact", &table, "--nocapture", "--test-threads=1"])
            .env(SCENARIO_ROW_ENV, row)
            .env("PATH", &path);
        // Hang-guarded: a hung row is killed and fails here with the child's
        // output, instead of stalling until nextest's external termination.
        let output = orbit_common::test_env::run_child_test(&mut command, &table, logs.path());
        // The shimmed `cargo` forces a deliberate `SKIP: <row>: ... cargo-nextest ...`
        // notice in the child; suppress only that deliberate line from outer stderr
        // so the affected-test relay records only genuine host coverage gaps.
        let expected_skip = format!("SKIP: {row}: ");
        orbit_common::test_env::assert_child_test_passed_filtering(
            &table,
            output.status,
            &output.stdout,
            &output.stderr,
            |line| !(line.starts_with(&expected_skip) && line.contains("cargo-nextest")),
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success(),
            "an unavailable nextest row still exits zero for {row}:\n{stdout}\n{stderr}"
        );
        let transcript = format!("{stdout}\n{stderr}");
        assert!(
            transcript.contains(&format!("SKIP: {row}:")) && transcript.contains("cargo-nextest"),
            "the row reports cargo-nextest as unavailable for {row}:\n{transcript}"
        );
        assert!(
            !transcript.contains(&format!("qa-scenario-pass: {row}")),
            "an unavailable row takes no pass credit for {row}:\n{transcript}"
        );
        combined_stdout.push_str(&stdout);
        combined_stdout.push('\n');
        combined_stderr.push_str(&stderr);
        combined_stderr.push('\n');
    }
    assert_qa_boundary_withholds_nextest_credit(&combined_stdout, &combined_stderr);
}

fn assert_qa_boundary_withholds_nextest_credit(stdout: &str, stderr: &str) {
    let dir = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir())
        .expect("qa boundary directory");
    let script =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/qa/test-qa-full-sweep.py");
    std::fs::write(dir.path().join("stdout.txt"), stdout).expect("write captured stdout");
    std::fs::write(dir.path().join("stderr.txt"), stderr).expect("write captured stderr");
    std::fs::write(
        dir.path().join("rows.json"),
        serde_json::to_string(&NEXTEST_ROWS).expect("row names"),
    )
    .expect("write row names");
    std::fs::write(dir.path().join("check.py"), QA_BOUNDARY_CHECK).expect("write qa check");
    let mut command = std::process::Command::new("python3");
    command
        .arg(dir.path().join("check.py"))
        .arg(&script)
        .arg(dir.path());
    // Same hang guard as the re-executed rows: bounded, kills and reports
    // the child's output on timeout instead of stalling indefinitely.
    let output = orbit_common::test_env::run_child_test_within(
        &mut command,
        "qa_boundary_check",
        dir.path(),
        orbit_common::test_env::FIXTURE_STEP_DEADLINE,
        orbit_common::test_env::FIXTURE_STEP_DEADLINE,
    );
    let report_text = String::from_utf8_lossy(&output.stdout);
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "qa boundary check failed:\n{report_text}\n{errors}"
    );
    let report: Value = serde_json::from_str(&report_text).expect("qa boundary json");
    assert_eq!(
        report["credited"].as_array().map(Vec::len),
        Some(0),
        "passing rows must not include an unavailable nextest row: {report}"
    );
    assert_eq!(
        report["outcome"], "NOT_RUN",
        "a SKIP notice withholds command credit: {report}"
    );
    assert_eq!(
        report["assertions"],
        json!([]),
        "withheld credit keeps no assertions: {report}"
    );
    let notices = report["notices"].to_string();
    let refused = report["refused"].as_str().unwrap_or("");
    assert!(
        refused.contains("did not complete required behavioral rows"),
        "required rows stay incomplete without a pass marker: {report}"
    );
    for row in NEXTEST_ROWS {
        assert!(
            notices.contains(row) && notices.contains("cargo-nextest"),
            "the notice names the unavailable row {row}: {report}"
        );
        assert!(
            refused.contains(row),
            "the required-row gate names {row}: {report}"
        );
    }
}

const QA_BOUNDARY_CHECK: &str = r#"
import importlib.util
import json
import re
import sys
from pathlib import Path

spec = importlib.util.spec_from_file_location("qa_sweep", sys.argv[1])
qa = importlib.util.module_from_spec(spec)
spec.loader.exec_module(qa)
root = Path(sys.argv[2])
stdout = (root / "stdout.txt").read_text(encoding="utf-8")
stderr = (root / "stderr.txt").read_text(encoding="utf-8")
rows = json.loads((root / "rows.json").read_text(encoding="utf-8"))
text = stdout + "\n" + stderr
completed = set(re.findall(r"(?m)^qa-scenario-pass: (\S+)$", text))
credited = sorted(set(rows) & completed)
# Cleanup is proven, so only the SKIP notice decides the outcome (unproven
# cleanup fails closed since ORB-24361).
evidence = {"stdout": stdout, "stderr": stderr, "exit_code": 0, "cleanup_verified": True}
notices = qa.execution_notices(dict(evidence))
settled = qa.finalize_result(dict(evidence), ["executed"], "candidate")
framed = {
    "stdout": (
        "running 1 test\n"
        "test review_baseline_hold::nextest_rows ... ok\n"
        "\n"
        "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s\n"
    ),
    "stderr": (
        "     Running tests/runtime/main.rs (/workspace/target/debug/deps/runtime-unavailable)\n"
        + "\n".join(notices)
    ),
    "exit_code": 0,
}
command = ["cargo", "test", "-p", "orbit-core", "--test", "runtime", "--", "--show-output"]
try:
    qa.validate_cargo_test_evidence(command, framed, (), rows)
except ValueError as error:
    refused = str(error)
else:
    refused = ""
sys.stdout.write(json.dumps({
    "credited": credited,
    "notices": notices,
    "outcome": settled["outcome"],
    "assertions": settled["assertions"],
    "refused": refused,
}))
"#;

/// When a review accepts a verified known-red required check alongside a
/// failed out-of-scope diagnostic, the certificate retains the failed
/// required record and the PR body's `## Review validation limits` section
/// states the known-red exception and diagnostic limitation accurately
/// instead of claiming every required check passed.
fn known_red_with_failed_diagnostic_describes_exception_and_limitation_in_pr_body() {
    let mut fx = fixture(RED, "after\n");
    fx.admit();
    fx.put_report(&json!({
        "schema_version": 1,
        "attempt_id": fx.input["admission"]["attempt_id"],
        "verdict": "reject",
        "summary": "Known-red required check plus unrelated diagnostic failure.",
        "findings": [],
        "validation": [
            {
                "id": "V1",
                "command": CHECK,
                "outcome": "failed",
                "role": "required",
                "sources": ["check.sh"],
                "baseline": {
                    "base_commit": fx.input["admission"]["base_sha"],
                    "outcome": "failed",
                    "failures": ["suite::broken"],
                },
            },
            {
                "id": "V2",
                "command": "sh unrelated-diag.sh",
                "outcome": "failed",
                "role": "diagnostic",
                "note": "unrelated pre-existing workspace check outside task scope",
                "sources": ["check.sh"],
            },
        ],
        "escalation": "The required check fails on the pinned base.",
    }));
    let settled = fx
        .settle()
        .expect("known-red required check with out-of-scope diagnostic settles accept");
    assert_eq!(settled["verdict"], "accept", "{settled}");

    let cert = certificate(&fx);
    assert_eq!(cert.verdict, ReviewVerdict::Accept);
    assert!(cert.validation_complete);
    assert_eq!(cert.known_red.len(), 1, "{:?}", cert.known_red);
    let required = cert
        .validation
        .iter()
        .find(|record| record.command == CHECK)
        .expect("required record retained");
    assert_eq!(
        required.outcome,
        ValidationOutcome::Failed,
        "known-red required record keeps its failed outcome"
    );

    let pr_body = settled["review_fixes"]
        .as_str()
        .expect("PR body review sections forwarded");
    assert!(
        pr_body.contains("## Review validation limits"),
        "PR body includes diagnostic limitations section: {pr_body}"
    );
    assert!(
        !pr_body.contains("Every required check passed on the reviewed head."),
        "PR body must not claim every required check passed under known red: {pr_body}"
    );
    assert!(
        pr_body.contains("known-red")
            && pr_body.contains(CHECK)
            && pr_body.contains("sh unrelated-diag.sh"),
        "PR body states both the known-red exception and the diagnostic limitation: {pr_body}"
    );
}

crate::scenario_table!(
    a_host_pass_without_tests_or_under_an_open_finding_never_accepts_scenarios,
    a_host_pass_without_tests_or_under_an_open_finding_never_accepts,
    a_check_failing_only_tests_the_base_fails_continues_as_known_red,
    known_red_with_failed_diagnostic_describes_exception_and_limitation_in_pr_body,
    an_env_prefixed_claim_on_a_registered_check_is_that_check,
    a_known_red_shaped_failure_the_host_cannot_vouch_for_still_refuses
);

crate::scenario_table!(
    settlement_replay_reconciles_missing_known_red_history,
    settlement_replay_reconciles_missing_known_red_history_scenario
);
