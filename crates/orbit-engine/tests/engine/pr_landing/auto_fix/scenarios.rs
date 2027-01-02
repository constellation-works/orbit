//! Resumed auto-fix authority through the public job and PR boundaries.

#[path = "publication_lease.rs"]
mod publication_lease;
#[path = "red_base_wait.rs"]
mod red_base_wait;
#[path = "shared_repair.rs"]
mod shared_repair;

use orbit_engine::HostEnvironment;
use orbit_types::workflow::{
    CI_CHECK_RERUN_EVENT, DeliveryRefusal, PR_AUTO_FIX_BASE_RED_EVENT, PrAutoFixBaseRed,
    PrAutoFixHeadFailure, PrAutoFixReadDeferral, PrAutoFixReadReset,
};
use std::cell::Cell;
use std::io::Write as _;
use std::rc::Rc;

use super::*;

pub(super) use shared_repair::decide_shared;

const REPAIR_ACTS: &[(&str, &str)] = &[
    ("checkpoint", "test_checkpoint"),
    ("pr_complete", "pr_complete"),
    ("step_failure_recovery", "test_ci_repair"),
    ("pr_conflict_recovery", "unexpected_conflict"),
];

/// Required-checks reads `pr_complete` makes on a failed head up to and
/// including the base-tip comparison.
const REQUIRED_READS_BEFORE_REPAIR_ADMISSION: usize = 4;

/// The provider's authenticated primary rate-limit answer to a failed-job log
/// read, as `gh run view --log-failed` renders it [ORB-20178].
const RATE_LIMITED_LOG: &str = "failed to get run log: HTTP 403: API rate limit exceeded for \
    user ID 270255973. (https://api.github.com/repos/orbit/test/actions/jobs/12/logs)";

type JobResult = Result<orbit_engine::JobOutcome, DispatchError>;

/// Row timer reporting its case identity and elapsed time; dropping the timer
/// (including on early return) always closes the row.
struct RowTimer {
    case: String,
    started: std::time::Instant,
}

#[allow(
    clippy::print_stderr,
    reason = "isolated regression rows report their identity and elapsed time"
)]
impl RowTimer {
    fn start(case: &str) -> Self {
        eprintln!("scenario: {case}");
        Self {
            case: case.to_string(),
            started: std::time::Instant::now(),
        }
    }
}

#[allow(
    clippy::print_stderr,
    reason = "isolated regression rows report their identity and elapsed time"
)]
impl Drop for RowTimer {
    fn drop(&mut self) {
        eprintln!(
            "scenario: {} row elapsed {:.3} s",
            self.case,
            self.started.elapsed().as_secs_f64()
        );
    }
}

fn cases(names: &str) -> std::str::SplitWhitespace<'_> {
    names.split_whitespace()
}

/// One isolated table test: every whitespace-separated row runs in a fresh
/// directory under the test sandbox. Each row names its case in every refusal.
fn auto_fix_table(name: &str, rows: &str, run: impl Fn(&str, &std::path::Path)) {
    isolated(name, |sandbox| {
        for case in cases(rows) {
            in_fresh_row(sandbox, |row| run(case, row));
        }
    });
}

fn script_repair_checkpoint(fx: &Fixture, host: &DeliveryHost) {
    host.script(
        "test_checkpoint",
        json!({"phase":"commit","task_id":TASK_ID,"commit_sha":fx.candidate}),
    );
}

fn script_workspace_checkpoint(fx: &Fixture, host: &DeliveryHost) {
    host.script(
        "test_checkpoint",
        json!({"workspace_path":fx.repo, "base_sha":fx.base_sha}),
    );
}

fn script_source_contract_repair(fx: &Fixture, host: &DeliveryHost) {
    script_source_contract_checks(fx, host, "source_contract", "true");
}

fn script_source_contract_checks(
    fx: &Fixture,
    host: &DeliveryHost,
    rollup: &str,
    validation: &str,
) {
    script_repair_checkpoint(fx, host);
    host.require_commands(&[validation]);
    fx.script_checks(&[rollup]);
}

fn failed_check_message(fx: &Fixture, host: &DeliveryHost, case: &str) -> String {
    fx.script_checks(&["failure"]);
    action(host, "pr_complete", &auto_fix_input(fx))
        .expect_err(case)
        .to_string()
}

fn failed_job_message(outcome: JobResult, case: &str) -> String {
    match outcome {
        Ok(result) => {
            assert!(!result.success, "{case}: {result:?}");
            result.message.unwrap_or_default()
        }
        Err(error) => error.to_string(),
    }
}

fn repair_dispatched_message(outcome: JobResult, case: &str) -> String {
    match outcome {
        Err(DispatchError::DeliveryRefused {
            refusal, message, ..
        }) => {
            assert_eq!(
                refusal,
                DeliveryRefusal::RepairDispatched,
                "{case}: {message}"
            );
            message
        }
        other => panic!("{case}: expected RepairDispatched hold, got {other:?}"),
    }
}

fn assert_refusal(error: &OrbitError, expected: DeliveryRefusal, case: &str) {
    assert!(
        matches!(error, OrbitError::DeliveryRefused { refusal, .. } if *refusal == expected),
        "{case}: expected {expected:?}, got {error}"
    );
}

fn assert_held_refusal(error: &OrbitError, refusal: DeliveryRefusal, case: &str) {
    assert_eq!(
        orbit_types::workflow::HeldFailure::of(
            Some(refusal.error_code()),
            Some(&error.to_string())
        ),
        Some(orbit_types::workflow::HeldFailure::DeliveryRefused(refusal)),
        "{case}: the run holds for the next auto-fix pass"
    );
}

fn plant_head_and_base_ci(fx: &Fixture, failed_log: &str, base: (&str, &str)) {
    plant_commit_ci(fx, &fx.candidate, 11, "failure", failed_log);
    plant_commit_ci(fx, &fx.base_sha, 21, base.0, base.1);
}

fn plant_shared_base_failure(fx: &Fixture, shared: &str) {
    plant_head_and_base_ci(fx, shared, ("failure", shared));
}

fn conflicting_red_base(row: &std::path::Path) -> (Fixture, DeliveryHost, String) {
    let (fx, host) = opened_review(row);
    let shared = "error[E0433]: cannot find module `broken_base`\n";
    plant_shared_base_failure(&fx, shared);
    fx.commit_on_base(FEATURE, "base conflicts with candidate\n");
    let tip = fx.remote_tip(BASE);
    (fx, host, tip)
}

fn failed_checks_without_prerequisite(row: &std::path::Path) -> (Fixture, DeliveryHost) {
    let (fx, host) = opened_review(row);
    fx.script_checks(&["failure"]);
    host.script("ci.prerequisite_evidence", json!({"evidence": null}));
    host.script(
        "ci.commit_jobs",
        json!({"jobs": [{
            "name": "test", "workflow": "CI", "conclusion": "failure",
            "run_id": 10, "job_id": 11, "failed_step": "Tests",
            "failed_steps": ["Tests"]
        }]}),
    );
    (fx, host)
}

fn auto_fix_input(fx: &Fixture) -> Value {
    let mut input = fx.complete_ungated_input();
    input["auto_fix"] = json!(true);
    input["completion"] = json!("review");
    input
}

fn is_check_repair(error: &str) -> bool {
    orbit_types::workflow::is_pr_auto_fix_check_repair(error)
}

fn read_deferral_entries(host: &DeliveryHost) -> Vec<TaskHistoryEntry> {
    host.history(TASK_ID)
        .into_iter()
        .filter(|entry| entry.event == "pr_auto_fix_read_deferred")
        .collect()
}

fn repair_attempts(host: &DeliveryHost) -> Vec<PrAutoFixAttempt> {
    pr_auto_fix_attempts(&host.history(TASK_ID), PR_NUMBER).unwrap()
}

fn rerun_count(host: &DeliveryHost) -> usize {
    host.history(TASK_ID)
        .iter()
        .filter(|entry| entry.event == CI_CHECK_RERUN_EVENT)
        .count()
}

fn repair_pushes(host: &DeliveryHost) -> Vec<PrAutoFixPush> {
    orbit_types::workflow::pr_auto_fix_pushes(&host.history(TASK_ID), PR_NUMBER).unwrap()
}

fn scripted_ran(host: &DeliveryHost, name: &str) -> bool {
    host.scripted_inputs.lock().unwrap().contains_key(name)
}

fn seed_attempt(
    host: &DeliveryHost,
    head: &str,
    blocker: PrAutoFixBlocker,
    attempt: u32,
    run_id: &str,
) {
    seed_auto_fix_history(
        host,
        PR_AUTO_FIX_ADMITTED_EVENT,
        &PrAutoFixAttempt {
            pr_number: PR_NUMBER.into(),
            head_sha: head.into(),
            blocker,
            attempt,
            budget: PR_AUTO_FIX_BUDGET,
            run_id: run_id.into(),
            crew: "fixture".into(),
            crew_source: "fixture".into(),
        },
    );
}

fn seed_spent(host: &DeliveryHost, from: u32, blocker: PrAutoFixBlocker, run_id: &str) {
    for attempt in from..=PR_AUTO_FIX_BUDGET {
        seed_attempt(host, &format!("spent-{attempt}"), blocker, attempt, run_id);
    }
}

fn reserve_base_update(host: &DeliveryHost, head: &str, base_sha: &str, cause: &str) {
    seed_auto_fix_history(
        host,
        orbit_types::workflow::PR_BASE_UPDATE_RESERVED_EVENT,
        &PrBaseUpdateReservation {
            execution: RUN_ID.into(),
            repository: "forge/remote".into(),
            pr_number: PR_NUMBER.into(),
            head_sha: head.into(),
            head_branch: BRANCH.into(),
            base_branch: BASE.into(),
            base_sha: base_sha.into(),
            deadline_ms: 1_100_000,
            evidence: json!({"cause": cause}),
        },
    );
}

pub(super) fn pr_landing_fixture_activity(name: &str, action: &str) -> ActivityV2 {
    ActivityV2 {
        description: name.into(),
        input_schema_json: Value::Null,
        output_schema_json: Value::Null,
        fs_profile: None,
        spec: ActivityV2Spec::Deterministic(DeterministicSpec {
            action: action.into(),
            config: Value::Null,
        }),
    }
}

fn run_job_with_audit(
    host: &DeliveryHost,
    mut job: orbit_types::workflow::JobV2,
    activities: &[(&str, &str)],
    run_id: &str,
    input: Value,
    resume: Option<&PipelineState>,
) -> (
    JobResult,
    Vec<orbit_types::workflow::activity_job::V2AuditEvent>,
) {
    let mut catalog = V2ActivityCatalog::new();
    for &(name, action) in activities {
        catalog.insert(name.to_string(), pr_landing_fixture_activity(name, action));
    }
    resolve_job_catalog_refs_for_execution(&mut job, &catalog).unwrap();
    let audit = tempfile::tempdir().unwrap();
    let (writer, _, _) = build_writer_and_sinks(audit.path(), run_id);
    let result = execute_job_with_resume(&job, input, run_id, writer.clone(), host, resume);
    let events = writer.events_snapshot().unwrap();
    (result, events)
}

fn run_job(
    host: &DeliveryHost,
    job: orbit_types::workflow::JobV2,
    activities: &[(&str, &str)],
    run_id: &str,
    input: Value,
    resume: Option<&PipelineState>,
) -> JobResult {
    run_job_with_audit(host, job, activities, run_id, input, resume).0
}

fn repair_job(input: Value) -> orbit_types::workflow::JobV2 {
    job_asset(json!([
        {"id":"commit","target":"activity:checkpoint","recovery_activity":"step_failure_recovery"},
        {"id":"complete_pr","target":"activity:pr_complete","recovery_activity":"pr_conflict_recovery","default_input":input}
    ]))
}

fn run_repair_job(host: &DeliveryHost, input: Value) -> JobResult {
    run_job(
        host,
        repair_job(input),
        REPAIR_ACTS,
        RUN_ID,
        json!({}),
        None,
    )
}

fn run_repair_to_done(fx: &Fixture, host: &DeliveryHost) -> JobResult {
    let mut input = auto_fix_input(fx);
    input["completion"] = json!("done");
    run_repair_job(host, input)
}

fn retry_repair_job(fx: &Fixture, host: &DeliveryHost, run_id: &str) -> JobResult {
    host.tasks
        .lock()
        .unwrap()
        .get_mut(TASK_ID)
        .unwrap()
        .job_run_id = Some(run_id.into());
    let mut input = auto_fix_input(fx);
    input["run_id"] = json!(run_id);
    input["job_run_id"] = json!(run_id);
    run_job(
        host,
        repair_job(input),
        REPAIR_ACTS,
        run_id,
        json!({}),
        None,
    )
}

fn run_repair_job_with_audit(
    host: &DeliveryHost,
    input: Value,
) -> (
    JobResult,
    Vec<orbit_types::workflow::activity_job::V2AuditEvent>,
) {
    run_job_with_audit(
        host,
        repair_job(input),
        REPAIR_ACTS,
        RUN_ID,
        json!({}),
        None,
    )
}

/// Completion whose conflict leaf cannot be redirected: no top-level step
/// declares `step_failure_recovery`.
fn unrouted_repair_job(input: Value) -> orbit_types::workflow::JobV2 {
    job_asset(json!([
        {"id":"commit","target":"activity:checkpoint"},
        {"id":"complete_pr","target":"activity:pr_complete","recovery_activity":"pr_conflict_recovery","default_input":input}
    ]))
}

fn run_unrouted_repair_job(host: &DeliveryHost, input: Value) -> JobResult {
    run_job(
        host,
        unrouted_repair_job(input),
        REPAIR_ACTS,
        RUN_ID,
        json!({}),
        None,
    )
}

/// Completion with no declared recovery at the step or job level: neither the
/// `complete_pr` step nor the job names a `recovery_activity` [ORB-23232].
fn undeclared_recovery_repair_job(input: Value) -> orbit_types::workflow::JobV2 {
    job_asset(json!([
        {"id":"commit","target":"activity:checkpoint"},
        {"id":"complete_pr","target":"activity:pr_complete","default_input":input}
    ]))
}

fn run_undeclared_recovery_repair_job(host: &DeliveryHost, input: Value) -> JobResult {
    run_job(
        host,
        undeclared_recovery_repair_job(input),
        REPAIR_ACTS,
        RUN_ID,
        json!({}),
        None,
    )
}

/// An admitted check-repair handoff at attempt 1 of budget 3, through the
/// public job run. A configured check-repair activity receives it; if that
/// activity runs and fails, the in-budget handoff holds the run instead of
/// ending it as a `pr_complete` failure [ORB-23738]. With none
/// configured, the in-budget handoff holds the run. An exhausted repair
/// budget still fails it. While the prior run may still be live, a new run on
/// the same head holds as `delivery_repair_dispatched`; once the held run is
/// terminal, a new authorized run with recovery configured admits another
/// repair attempt on that head while per-PR budget remains.
#[test]
fn admitted_check_repair_handoff_routes_holds_or_fails_with_the_budget() {
    auto_fix_table(
        "auto_fix::admitted_check_repair_handoff_routes_holds_or_fails_with_the_budget",
        "routed recovery_failed held undeclared-recovery-hold exhausted \
         mixed_exhausted source_exhausted",
        |case, row| {
            let (fx, host) = docs_only_pr(row);
            let mode = if case == "recovery_failed" {
                "recovery_fails"
            } else {
                "repair"
            };
            host.script("test_ci_repair", json!({"mode":mode}));
            script_source_contract_checks(
                &fx,
                &host,
                "source_contract",
                "test \"$(cat src/contract)\" = fixed",
            );
            if case == "exhausted" {
                seed_spent(&host, 1, PrAutoFixBlocker::FailedChecks, RUN_ID);
            } else if matches!(case, "mixed_exhausted" | "source_exhausted") {
                let reservations = if case == "mixed_exhausted" { 1 } else { 3 };
                for n in 1..=reservations {
                    seed_auto_fix_history(
                        &host,
                        orbit_types::workflow::SOURCE_REPAIR_RESERVED,
                        &json!({
                            "request_key": format!("source-{n}"),
                            "binding": {
                                "schema_version": 1, "workspace_id": "workspace", "task_id": TASK_ID,
                                "source_run_id": "source-run", "machine_id": "machine",
                                "source_digest": "digest", "task_digest": "digest", "repository": "owner/repo",
                                "remote_url": "https://example.test/repo.git", "branch": "branch",
                                "pull_request": PR_NUMBER, "pull_request_url": "https://example.test/pr",
                                "head_sha": "source-head", "base_sha": "base", "base_branch": "main"
                            },
                            "diagnosis": "repair", "authorized_by": "operator", "authorizer_provenance": "operator",
                            "authorized_at": Utc::now(), "attempt": n,
                            "review": {"contract_version": orbit_types::workflow::REVIEW_CONTRACT_VERSION,
                                "policy_version": 1, "timing": "none", "timing_source": "global",
                                "crew_source": "global", "budget": {"minutes": 30}, "captured_at": Utc::now()}
                        }),
                    );
                }
                if case == "mixed_exhausted" {
                    seed_attempt(&host, "spent-1", PrAutoFixBlocker::FailedChecks, 1, RUN_ID);
                    seed_attempt(&host, "spent-2", PrAutoFixBlocker::FailedChecks, 2, RUN_ID);
                }
            }
            let input = auto_fix_input(&fx);
            let outcome = match case {
                "routed" | "recovery_failed" => run_repair_job(&host, input),
                "undeclared-recovery-hold" => run_undeclared_recovery_repair_job(&host, input),
                _ => run_unrouted_repair_job(&host, input),
            };
            match case {
                "routed" => {
                    let result = outcome.expect("in-budget handoff enters check repair");
                    assert!(
                        result.success,
                        "configured check repair must not end as a pr_complete failure: {result:?}"
                    );
                    assert!(
                        scripted_ran(&host, "test_ci_repair"),
                        "the check-repair activity must run"
                    );
                    assert_eq!(repair_attempts(&host).len(), 1, "{case}");
                    let head = fx.head();
                    assert_green_repair_published(
                        &fx,
                        &host,
                        &result.pipeline["complete_pr"]["merge"],
                        &head,
                        case,
                    );
                }
                "recovery_failed" => {
                    let error = outcome.expect_err("a failed recovery holds the in-budget handoff");
                    match error {
                        DispatchError::DeliveryRefused {
                            refusal, message, ..
                        } => {
                            assert_eq!(
                                refusal,
                                DeliveryRefusal::RepairDispatched,
                                "{case}: {message}"
                            );
                            assert!(
                                message.contains("attempt 1 of 3"),
                                "{case}: in-budget handoff must stay on the hold: {message}"
                            );
                            assert!(is_check_repair(&message), "{case}: {message}");
                        }
                        other => panic!("{case}: expected a typed hold, got {other}"),
                    }
                    assert!(
                        scripted_ran(&host, "test_ci_repair"),
                        "the check-repair activity must run"
                    );
                    assert_eq!(repair_attempts(&host).len(), 1, "{case}");
                    assert!(repair_pushes(&host).is_empty(), "{case}");
                    assert_candidate_head_unchanged(&fx, case);
                    assert_no_merge_or_landing(&fx, &host, TaskStatus::Review, case);
                }
                "held" | "undeclared-recovery-hold" => {
                    let error = outcome.expect_err(case);
                    assert_eq!(
                        error.failure_code(),
                        "delivery_check_repair_activity_absent",
                        "{case}: {error}"
                    );
                    match error {
                        DispatchError::DeliveryRefused {
                            refusal, message, ..
                        } => {
                            assert_eq!(
                                refusal,
                                DeliveryRefusal::CheckRepairActivityAbsent,
                                "{case}: {message}"
                            );
                            assert!(
                                message.contains("attempt 1 of 3"),
                                "{case}: in-budget handoff must stay on the hold: {message}"
                            );
                            if case == "held" {
                                assert!(
                                    message.contains(
                                        "starting a new authorized delivery run on the same head admits another repair attempt while per-PR budget remains"
                                    ),
                                    "{case}: hold diagnostic must explain same-head retry from a new authorized run: {message}"
                                );
                            }
                            assert!(is_check_repair(&message), "{case}: {message}");
                        }
                        other => panic!("{case}: expected a typed hold, got {other}"),
                    }
                    assert!(
                        !scripted_ran(&host, "test_ci_repair"),
                        "{case}: no repair agent runs when the activity is absent"
                    );
                    assert_eq!(repair_attempts(&host).len(), 1, "{case}");
                    assert_candidate_head_unchanged(&fx, case);
                    assert_no_merge_or_landing(&fx, &host, TaskStatus::Review, case);

                    // The undeclared row [ORB-23232] stops after proving the
                    // hold without step- or job-level recovery configured.
                    if case == "undeclared-recovery-hold" {
                        return;
                    }

                    // While the prior run may still be live, a new delivery on
                    // the same head holds as a duplicate and leaves the head
                    // untouched.
                    let attempts = repair_attempts(&host);
                    host.record_run_state(RUN_ID, orbit_types::workflow::JobRunState::Running);
                    let live_retry_run = "jrun-live-prior";
                    assert_ne!(attempts[0].run_id, live_retry_run);
                    let retry_error = retry_repair_job(&fx, &host, live_retry_run).expect_err(
                        "a new run while the prior run may be live holds as a duplicate",
                    );
                    assert_eq!(
                        retry_error.failure_code(),
                        "delivery_repair_dispatched",
                        "{retry_error}"
                    );
                    assert!(!scripted_ran(&host, "test_ci_repair"));
                    assert_eq!(repair_attempts(&host), attempts);
                    assert!(repair_pushes(&host).is_empty());
                    assert_candidate_head_unchanged(&fx, case);
                    assert_no_merge_or_landing(&fx, &host, TaskStatus::Review, case);
                    let retry_message = retry_error.to_string();
                    assert!(
                        retry_message
                            .contains("starting a new authorized delivery run on the same head")
                            && retry_message.contains("repair and publish a new head"),
                        "a duplicate hold must give actionable guidance for both live-run wait and terminal retry: {retry_error}"
                    );

                    // Once the held prior run is recorded as terminal, a new
                    // authorized delivery run with recovery configured admits a
                    // second attempt on the same head and repairs it.
                    host.record_run_state(RUN_ID, orbit_types::workflow::JobRunState::Held);
                    let retry_run = "jrun-recovery-configured";
                    assert_ne!(attempts[0].run_id, retry_run);
                    let retry_result = retry_repair_job(&fx, &host, retry_run)
                    .expect("a new authorized run after a terminal Held run admits another attempt on the same head");
                    assert!(
                        retry_result.success,
                        "configured check repair after a terminal Held run must succeed: {retry_result:?}"
                    );
                    assert!(
                        scripted_ran(&host, "test_ci_repair"),
                        "the check-repair activity must run on the new authorized attempt"
                    );
                    let updated_attempts = repair_attempts(&host);
                    assert_eq!(updated_attempts.len(), 2, "{case}");
                    assert_eq!(updated_attempts[1].attempt, 2, "{case}");
                    assert_eq!(updated_attempts[1].run_id, retry_run, "{case}");
                    assert_eq!(updated_attempts[1].head_sha, fx.candidate, "{case}");
                    let head = fx.head();
                    assert_green_repair_published_for_run(
                        &fx,
                        &host,
                        &retry_result.pipeline["complete_pr"]["merge"],
                        &head,
                        retry_run,
                        case,
                    );
                }
                "exhausted" | "mixed_exhausted" | "source_exhausted" => {
                    let error = match outcome {
                        Ok(result) => {
                            assert!(!result.success, "{result:?}");
                            result.message.unwrap_or_default()
                        }
                        Err(error) => {
                            assert!(
                                !matches!(error, DispatchError::DeliveryRefused { .. }),
                                "an exhausted repair budget is a failure, not a hold: {error}"
                            );
                            error.to_string()
                        }
                    };
                    assert!(
                        error.contains("auto_fix_budget_exhausted"),
                        "{case}: {error}"
                    );
                    assert!(
                        !scripted_ran(&host, "test_ci_repair"),
                        "an exhausted budget does not enter check repair"
                    );
                    let (reservations, watcher_count) = match case {
                        "mixed_exhausted" => (1, 2),
                        "source_exhausted" => (3, 0),
                        _ => (0, 3),
                    };
                    assert!(error.contains("3 repairs are spent"), "{case}: {error}");
                    assert!(
                        error.contains(&format!("{reservations} source-repair reservations")),
                        "{case}: {error}"
                    );
                    for n in 1..=watcher_count {
                        assert!(error.contains(&format!("spent-{n}")), "{case}: {error}");
                    }
                    assert_eq!(repair_attempts(&host).len(), watcher_count, "{case}");
                    assert_no_merge_or_landing(&fx, &host, TaskStatus::Review, case);
                }
                other => panic!("unknown case {other}"),
            }
        },
    );
}

/// Repair input with an explicit watch budget. The prerequisite clock and the
/// poll wait advance together, so holds reach their deadline without a
/// wall-clock sleep.
fn waited_auto_fix_input(
    fx: &Fixture,
    max_wait_seconds: u64,
    poll_interval_seconds: Option<u64>,
) -> Value {
    let mut input = auto_fix_input(fx);
    input["max_wait_seconds"] = json!(max_wait_seconds);
    if let Some(poll) = poll_interval_seconds {
        input["poll_interval_seconds"] = json!(poll);
    }
    input
}

fn expire_during_read(host: &DeliveryHost, input: &Value, label: &str, case: &str) -> OrbitError {
    const START: u64 = 1_000_000;
    let clock = std::rc::Rc::new(std::cell::Cell::new(START));
    let sampled = std::rc::Rc::clone(&clock);
    let observed = std::rc::Rc::new(std::cell::Cell::new(false));
    let seen = std::rc::Rc::clone(&observed);
    let expected_label = label.to_owned();
    let case_name = case.to_owned();
    let result = orbit_engine::test_support::with_prerequisite_clock(
        move || sampled.get(),
        move |actual, remaining| {
            if actual == expected_label {
                if expected_label == "prerequisite log" {
                    assert!(remaining <= 5_000, "{case_name}");
                }
                seen.set(true);
                clock.set(START + 5_001);
            }
        },
        || action(host, "pr_complete", input),
    );
    assert!(observed.get(), "{case}: {label} read carries the deadline");
    result.expect_err(case)
}

/// Charge prerequisite reads and retry waits to the same completion budget.
fn complete_with_retry_probe(
    host: &DeliveryHost,
    input: &Value,
    clock: &Rc<Cell<u64>>,
    on_wait: impl Fn(u64, u64) + 'static,
) -> Result<Value, OrbitError> {
    let sampled = Rc::clone(clock);
    let advancing = Rc::clone(clock);
    orbit_engine::test_support::with_prerequisite_clock(
        move || {
            let now = sampled.get();
            sampled.set(now + 1);
            now
        },
        |_, _| {},
        || {
            orbit_engine::test_support::with_vcs_retry_wait(
                move |duration| {
                    let millis = u64::try_from(duration.as_millis()).unwrap();
                    let now = advancing.get() + millis;
                    advancing.set(now);
                    on_wait(millis, now);
                },
                || action(host, "pr_complete", input),
            )
        },
    )
}

/// The candidate head and its published pin are untouched; the refusal names
/// its table case.
fn assert_candidate_head_unchanged(fx: &Fixture, case: &str) {
    assert_eq!(fx.head(), fx.candidate, "{case}");
    assert_eq!(fx.remote_tip(BRANCH), fx.candidate, "{case}");
}

/// The validated head recorded for `run_id`; the refusal names its table case.
fn assert_validated_head_for_run(host: &DeliveryHost, run_id: &str, expected: &str, case: &str) {
    assert_eq!(
        host.validation_log(TASK_ID, &format!("validation/{run_id}/0.json"))["tested_head"],
        expected,
        "{case}"
    );
}

/// The validated head recorded for this run; the refusal names its table case.
fn assert_validated_head(host: &DeliveryHost, expected: &str, case: &str) {
    assert_validated_head_for_run(host, RUN_ID, expected, case);
}

/// A green repair is published on the same PR and watched to a mergeable
/// head; the refusal names its table case.
fn assert_green_repair_published(
    fx: &Fixture,
    host: &DeliveryHost,
    merge: &Value,
    head: &str,
    case: &str,
) {
    assert_green_repair_published_for_run(fx, host, merge, head, RUN_ID, case);
}

fn assert_green_repair_published_for_run(
    fx: &Fixture,
    host: &DeliveryHost,
    merge: &Value,
    head: &str,
    run_id: &str,
    case: &str,
) {
    assert_ne!(head, fx.candidate, "{case}");
    assert_eq!(fx.remote_tip(BRANCH), head, "{case}");
    assert_eq!(merge["head_sha"], head, "{case}");
    assert_eq!(merge["reason"], "auto_fix_mergeable", "{case}");
    assert_validated_head_for_run(host, run_id, head, case);
}

/// Script every unexpected recovery or failure action so the row can prove
/// none ran; the refusal names its table case.
fn arm_unexpected_actions(host: &DeliveryHost, actions: &[&str]) {
    for action in actions {
        host.script(action, json!({}));
    }
}

fn assert_no_unexpected_ran(host: &DeliveryHost, actions: &[&str], case: &str) {
    for action in actions {
        assert!(!scripted_ran(host, action), "{case}: {action} must not run");
    }
}

/// Read-modify-write one forge JSON fixture; shared by the suspect-history
/// rows that rewrite recorded runs and jobs.
fn rewrite_forge_json(path: &std::path::Path, update: impl FnOnce(&mut Value)) {
    let mut value: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    update(&mut value);
    fs::write(path, serde_json::to_vec(&value).unwrap()).unwrap();
}

/// Phase-one harness shared by the older-green-base hold rows: setup plus
/// completion, observed by independent final recovery, never succeeding.
fn completion_with_final_recovery(
    input: &Value,
    conflict_recovery: bool,
) -> orbit_types::workflow::JobV2 {
    let mut complete =
        json!({"id":"complete_pr","target":"activity:pr_complete","default_input":input});
    if conflict_recovery {
        complete["recovery_activity"] = json!("pr_conflict_recovery");
    }
    let mut job = job_asset(json!([
        {"id":"setup","target":"activity:checkpoint"},
        complete
    ]));
    job.final_recovery_activity = Some("decide".into());
    job
}

fn green_base_hold_activities() -> [(&'static str, &'static str); 4] {
    [
        ("checkpoint", "test_checkpoint"),
        ("pr_complete", "pr_complete"),
        ("pr_conflict_recovery", "unexpected_step"),
        ("decide", "test_final_decision"),
    ]
}

/// Point a recorded run's retry lineage at its source; the refusal names its
/// table case.
fn set_retry_source(host: &DeliveryHost, run: &str, parent: Option<&str>) {
    host.runs
        .lock()
        .unwrap()
        .get_mut(run)
        .unwrap()
        .retry_source_run_id = parent.map(str::to_string);
}

/// No completion path widens the task context; the refusal names its case.
fn assert_no_context_widening(host: &DeliveryHost, context: &[String], case: &str) {
    assert!(host.widenings().is_empty(), "{case}");
    assert_eq!(host.task(TASK_ID).context_files, context, "{case}");
    assert!(
        !host
            .history(TASK_ID)
            .iter()
            .any(|entry| entry.event == "context_files_widened"),
        "{case}"
    );
}

fn opened_review(row: &std::path::Path) -> (Fixture, DeliveryHost) {
    let fx = Fixture::new(row);
    let host = DeliveryHost::new(&fx.repo, TaskStatus::Review);
    open_for_completion(&fx, &host);
    (fx, host)
}

fn docs_only_pr(row: &std::path::Path) -> (Fixture, DeliveryHost) {
    docs_only_pr_with_base(row, &[("src/contract", "broken\n")])
}

/// A docs-only PR whose base also tracks the one-character file `x`.
fn one_char_pr(row: &std::path::Path) -> (Fixture, DeliveryHost) {
    docs_only_pr_with_base(row, &[("src/contract", "broken\n"), ("x", "original\n")])
}

fn docs_only_pr_with_base(
    row: &std::path::Path,
    files: &[(&str, &str)],
) -> (Fixture, DeliveryHost) {
    let mut fx = Fixture::new(row);
    fs::create_dir_all(fx.repo.join(".git/info")).unwrap();
    fs::write(fx.repo.join(".git/info/exclude"), ".orbit/\n").unwrap();
    fx.commit_files_on_base(files);
    git(&fx.repo, &["reset", "--hard", BASE]);
    fx.base_sha = fx.head();
    delete_remote_branch(&fx, BRANCH);
    fx.candidate = fx.commit("README.md", "documentation only\n");
    let host = DeliveryHost::new(&fx.repo, TaskStatus::Review);
    host.set_context_files(TASK_ID, &["file:README.md"]);
    action(
        &host,
        "pr_open",
        &fx.open_input(&fx.candidate, &fx.base_sha),
    )
    .unwrap();
    (fx, host)
}

// A successful publication checkpoint deliberately keeps H0 when completion
// fails after repairing it. Resume executes completion as R2, retaining R0's
// task/worktree ownership but inheriting only its durable ancestor authority.
fn resume_auto_fix(fx: &Fixture, host: &DeliveryHost, reviewed: bool) -> Result<Value, String> {
    let mut input = auto_fix_input(fx);
    if reviewed {
        input["reviewed_head_sha"] = json!(fx.candidate);
    }
    resume_completion(fx, host, input)
}

/// [`resume_auto_fix`] with the completion step's own `input`.
fn resume_completion(fx: &Fixture, host: &DeliveryHost, mut input: Value) -> Result<Value, String> {
    input["published_head_sha"] = json!("{{ steps.push.output.local_sha }}");
    host.script("test_stub_checkpoint", json!({"unexpected": true}));
    let mut resume = PipelineState::new(RUN_ID.into(), "fixture-job".into(), json!({}));
    resume.step_states = BTreeMap::from([
        (0, orbit_types::workflow::JobRunState::Success),
        (1, orbit_types::workflow::JobRunState::Success),
        (2, orbit_types::workflow::JobRunState::Failed),
    ]);
    resume.step_outputs = BTreeMap::from([
        (0, json!({"commit_sha": fx.candidate})),
        (1, json!({"local_sha": fx.candidate})),
    ]);
    let outcome = run_job(
        host,
        job_asset(json!([
            {"id": "commit", "target": "activity:fixture_checkpoint"},
            {"id": "push", "target": "activity:fixture_checkpoint"},
            {"id": "complete_pr", "target": "activity:pr_complete", "default_input": input}
        ])),
        &[
            ("fixture_checkpoint", "test_stub_checkpoint"),
            ("pr_complete", "pr_complete"),
        ],
        "jrun-resumed",
        json!({}),
        Some(&resume),
    )
    .map_err(|error| error.to_string())?;
    assert!(
        !scripted_ran(host, "test_stub_checkpoint"),
        "successful prefix is restored, never replayed"
    );
    if !outcome.success {
        return Err(outcome.message.unwrap_or_default());
    }
    Ok(outcome.pipeline["complete_pr"].clone())
}

pub(super) fn seed_auto_fix_history(
    host: &DeliveryHost,
    event: &str,
    note: &impl serde::Serialize,
) {
    seed_auto_fix_history_decision(host, event, note, None);
}

fn seed_auto_fix_history_decision(
    host: &DeliveryHost,
    event: &str,
    note: &impl serde::Serialize,
    decision: Option<TaskDecision>,
) {
    host.history
        .lock()
        .unwrap()
        .entry(TASK_ID.into())
        .or_default()
        .push(TaskHistoryEntry {
            actor: None,
            at: Utc::now(),
            by: "system".into(),
            event: event.into(),
            note: Some(serde_json::to_string(note).unwrap()),
            from_status: None,
            to_status: None,
            operation_id: None,
            decision,
            surface: None,
            caller: None,
        });
}

fn auto_fix_resume_fixture(row: &std::path::Path) -> (Fixture, DeliveryHost) {
    let fx = Fixture::new(row);
    let host = DeliveryHost::new(&fx.repo, TaskStatus::Review);
    action(
        &host,
        "pr_open",
        &fx.open_input(&fx.candidate, &fx.base_sha),
    )
    .unwrap();
    for (run, parent, state) in [
        (RUN_ID, None, "failed"),
        ("jrun-middle", Some(RUN_ID), "failed"),
        ("jrun-resumed", Some("jrun-middle"), "running"),
    ] {
        host.runs.lock().unwrap().insert(
            run.into(),
            serde_json::from_value(json!({
                "run_id": run, "job_id": "fixture-job", "attempt": 1, "state": state,
                "scheduled_at": Utc::now(), "created_at": Utc::now(),
                "retry_source_run_id": parent
            }))
            .unwrap(),
        );
    }
    seed_attempt(
        &host,
        &fx.candidate,
        PrAutoFixBlocker::FailedChecks,
        1,
        RUN_ID,
    );
    (fx, host)
}

#[test]
fn auto_fix_resume_adopts_only_source_lineage_publication_chains() {
    auto_fix_table(
        "auto_fix::auto_fix_resume_adopts_only_source_lineage_publication_chains",
        "published unrelated wrong_pr wrong_branch noncontiguous changed_head reviewed budget cross_job missing_parent cycle",
        |case, row| {
            let (fx, host) = auto_fix_resume_fixture(row);
            if case == "unrelated" {
                set_retry_source(&host, "jrun-middle", None);
            } else if case == "cross_job" {
                host.runs.lock().unwrap().get_mut(RUN_ID).unwrap().job_id = "other-job".into();
            } else if case == "missing_parent" {
                set_retry_source(&host, "jrun-middle", Some("missing"));
            } else if case == "cycle" {
                set_retry_source(&host, RUN_ID, Some("jrun-resumed"));
            }
            let mut repair = fx.commit("repair.txt", "repair\n");
            seed_auto_fix_history(
                &host,
                PR_AUTO_FIX_PUSHED_EVENT,
                &PrAutoFixPush {
                    pr_number: if case == "wrong_pr" { "99" } else { PR_NUMBER }.into(),
                    from_head_sha: if case == "noncontiguous" {
                        fx.base_sha.clone()
                    } else {
                        fx.candidate.clone()
                    },
                    to_head_sha: repair.clone(),
                    blocker: PrAutoFixBlocker::FailedChecks,
                    run_id: RUN_ID.into(),
                },
            );
            if case == "published" {
                let next = fx.commit("repair2.txt", "next repair\n");
                for (by, from, to) in [
                    ("system", next.as_str(), "earlier-tip"),
                    ("operator", repair.as_str(), "retained-tip"),
                ] {
                    let note = serde_json::to_string(&PrAutoFixPush {
                        pr_number: PR_NUMBER.into(),
                        from_head_sha: from.into(),
                        to_head_sha: to.into(),
                        blocker: PrAutoFixBlocker::Conflict,
                        run_id: "jrun-middle".into(),
                    })
                    .unwrap();
                    host.history
                        .lock()
                        .unwrap()
                        .entry(TASK_ID.into())
                        .or_default()
                        .push(
                            TaskHistoryEntry::new(Utc::now(), by, PR_AUTO_FIX_PUSHED_EVENT)
                                .with_note(Some(note)),
                        );
                }
                seed_auto_fix_history(
                    &host,
                    PR_AUTO_FIX_ADMITTED_EVENT,
                    &PrAutoFixAttempt {
                        pr_number: PR_NUMBER.into(),
                        head_sha: repair.clone(),
                        blocker: PrAutoFixBlocker::Conflict,
                        attempt: 2,
                        budget: PR_AUTO_FIX_BUDGET,
                        run_id: "jrun-middle".into(),
                        crew: "fixture".into(),
                        crew_source: "fixture".into(),
                    },
                );
                seed_auto_fix_history(
                    &host,
                    PR_AUTO_FIX_PUSHED_EVENT,
                    &PrAutoFixPush {
                        pr_number: PR_NUMBER.into(),
                        from_head_sha: repair,
                        to_head_sha: next.clone(),
                        blocker: PrAutoFixBlocker::Conflict,
                        run_id: "jrun-middle".into(),
                    },
                );
                repair = next;
            }
            if case == "wrong_branch" {
                git(
                    &fx.repo,
                    &[
                        "push",
                        "origin",
                        &format!("{repair}:refs/heads/other-branch"),
                    ],
                );
                fs::write(fx.forge.join("pr-head"), "other-branch\n").unwrap();
            }
            if case == "changed_head" {
                fx.commit("foreign.txt", "foreign\n");
            }
            // Exercise the publication ledger alone, independently of
            // the local-repair admission consumer.
            git(&fx.repo, &["reset", "--hard", &fx.candidate]);
            if case == "budget" {
                seed_spent(&host, 2, PrAutoFixBlocker::Conflict, RUN_ID);
                fx.script_checks(&["dirty"]);
            } else {
                fx.script_checks(&["pending", "success"]);
            }
            let result = resume_auto_fix(&fx, &host, case == "reviewed");
            if case == "published" {
                let output = result.expect(
                    "resume must watch the source-run repair instead of refusing H1 as stale",
                );
                assert_eq!(output["merge"]["reason"], "auto_fix_mergeable");
                assert_eq!(output["merge"]["head_sha"], repair);
            } else {
                let error = result.expect_err(case);
                let expected = match case {
                    "reviewed" => "review_gate_stale",
                    "budget" => "auto_fix_budget_exhausted",
                    "cross_job" | "missing_parent" | "cycle" => "auto_fix",
                    _ => "delivery_evidence_stale",
                };
                assert!(error.contains(expected), "{case}: {error}");
            }
            assert_no_merge_or_landing(&fx, &host, TaskStatus::Review, case);
            assert_eq!(
                repair_attempts(&host).len(),
                if case == "budget" {
                    3
                } else if case == "published" {
                    2
                } else {
                    1
                }
            );
        },
    );
}

fn assert_no_validation_evidence(host: &DeliveryHost, case: &str) {
    assert!(
        host.artifacts
            .lock()
            .unwrap()
            .keys()
            .all(|(_, path)| !path.starts_with("validation/")),
        "{case}"
    );
}

/// Move the checkout between admission, command execution and the writer's
/// final observation. Each refusal must leave the published branch untouched.
fn repair_validation_case(fx: &Fixture, host: &DeliveryHost, case: &str) -> Option<&'static str> {
    const DIRTY: &str = "staged, tracked, or untracked";
    let repo = fx.repo.clone();
    if !case.starts_with("empty_") {
        host.require_commands(&[match case {
            "validation_failed" => "exit 23",
            "during_dirty" => "echo changed >> repair.txt",
            "during_branch" => "git checkout -b other-branch",
            "during_revision" => "git commit --allow-empty -m drift",
            _ => "test -f repair.txt",
        }]);
    }
    match case {
        "push_drift" => {
            *host.before_push.lock().unwrap() = Some(Box::new(move || {
                git(
                    &repo,
                    &["commit", "--allow-empty", "-m", "after validation"],
                );
            }));
            return Some("moved from validated head");
        }
        "during_dirty" => return Some(DIRTY),
        "during_branch" => return Some("checked-out source branch moved"),
        "during_revision" => return Some("checked-out HEAD moved"),
        _ => {}
    }
    let change = case
        .strip_prefix("empty_")
        .or_else(|| case.strip_prefix("required_"))?;
    let expected = match change {
        "branch" | "revision" => "repair candidate moved",
        "base" => "does not descend",
        _ => DIRTY,
    };
    let change = change.to_owned();
    *host.before_validation.lock().unwrap() = Some(Box::new(move || {
        match change.as_str() {
            "dirty" => fs::write(repo.join("repair.txt"), "changed").unwrap(),
            "staged" => {
                fs::write(repo.join("repair.txt"), "staged").unwrap();
                git(&repo, &["add", "repair.txt"]);
            }
            "untracked" => fs::write(repo.join("extra"), "changed").unwrap(),
            "branch" => {
                git(&repo, &["checkout", "-b", "other-branch"]);
            }
            "revision" => {
                git(&repo, &["commit", "--allow-empty", "-m", "drift"]);
            }
            "base" => {
                // Keep the pinned head but cut off its ancestry at that commit.
                let dir = git(&repo, &["rev-parse", "--absolute-git-dir"]);
                let head = git(&repo, &["rev-parse", "HEAD"]);
                fs::write(
                    std::path::Path::new(&dir).join("shallow"),
                    format!("{head}\n"),
                )
                .unwrap();
            }
            _ => unreachable!(),
        }
    }));
    Some(expected)
}

#[test]
fn auto_fix_resume_publishes_source_admitted_local_repair_safely() {
    auto_fix_table(
        "auto_fix::auto_fix_resume_publishes_source_admitted_local_repair_safely",
        "unpublished reviewed remote_moved validation_failed unrelated detached wrong_branch \
         empty_dirty empty_staged empty_untracked empty_branch empty_revision empty_base \
         required_dirty required_branch required_revision required_base \
         during_dirty during_branch during_revision push_drift",
        |case, row| {
            let (fx, host) = auto_fix_resume_fixture(row);
            if case == "unrelated" {
                set_retry_source(&host, "jrun-middle", None);
            }
            fs::write(fx.repo.join("repair.txt"), "repair\n").unwrap();
            git(&fx.repo, &["add", "repair.txt"]);
            git(&fx.repo, &["commit", "-m", "admitted repair"]);
            let repair = fx.head();
            let rejection = repair_validation_case(&fx, &host, case);
            if case == "remote_moved" {
                git(&fx.repo, &["push", "origin", BRANCH]);
                fx.commit("foreign.txt", "foreign\n");
                git(&fx.repo, &["reset", "--hard", &repair]);
            } else if case == "detached" {
                git(&fx.repo, &["checkout", "--detach"]);
            } else if case == "wrong_branch" {
                git(&fx.repo, &["checkout", "-b", "other-branch"]);
            }
            fx.script_checks(&["success"]);
            let remote_before = fx.remote_tip(BRANCH);
            let result = resume_auto_fix(&fx, &host, case == "reviewed");
            match (case, rejection) {
                (_, Some(expected)) => {
                    let error = result.expect_err(case);
                    assert!(error.contains(expected), "{case}: {error}");
                    assert_eq!(fx.remote_tip(BRANCH), remote_before, "{case}");
                    if case == "push_drift" {
                        assert_validated_head(&host, &repair, case);
                    } else {
                        assert_no_validation_evidence(&host, case);
                    }
                }
                ("unpublished", _) => {
                    let output = result.expect("source-admitted committed repair must validate, publish and watch on resume");
                    assert_eq!(output["merge"]["head_sha"], repair);
                    assert_eq!(fx.remote_tip(BRANCH), repair);
                    let pushes = repair_pushes(&host);
                    assert_eq!(pushes.len(), 1);
                    assert_eq!(pushes[0].run_id, "jrun-resumed");
                    assert_eq!(pushes[0].from_head_sha, fx.candidate);
                }
                ("reviewed", _) => {
                    let output = result
                        .expect("resumed reviewed repair returns to review before publication");
                    assert_eq!(output["re_review_required"], true);
                    assert_eq!(output["rebased"]["head_sha"], repair);
                    assert_eq!(fx.remote_tip(BRANCH), fx.candidate);
                }
                ("remote_moved" | "validation_failed", _) => {
                    let error = result.expect_err(case);
                    let expected = if case == "remote_moved" {
                        "moved away"
                    } else {
                        "23"
                    };
                    assert!(error.contains(expected), "{case}: {error}");
                    assert_eq!(
                        fx.remote_tip(BRANCH),
                        remote_before,
                        "failed repair must leave the remote unchanged"
                    );
                }
                _ => {
                    result.expect("without admitted branch ownership completion only watches H0");
                    assert_eq!(fx.remote_tip(BRANCH), fx.candidate);
                }
            }
            assert_no_merge_or_landing(&fx, &host, TaskStatus::Review, case);
            assert_eq!(repair_attempts(&host).len(), 1);
            if case != "unpublished" {
                assert!(
                    orbit_types::workflow::pr_auto_fix_pushes(&host.history(TASK_ID), PR_NUMBER)
                        .unwrap()
                        .is_empty()
                );
            }
        },
    );
}

/// [ORB-32230] A local check repair ready to publish while `origin/<head>`
/// moved away from the authorized head holds as `HeadChanged`: the
/// `auto_fix_stopped:` diagnostic is preserved and nothing is pushed.
#[test]
fn publish_local_repair_moved_remote_holds_as_head_changed() {
    auto_fix_table(
        "auto_fix::publish_local_repair_moved_remote_holds_as_head_changed",
        "moved",
        |case, row| {
            let (fx, host) = auto_fix_resume_fixture(row);
            fs::write(fx.repo.join("repair.txt"), "repair\n").unwrap();
            git(&fx.repo, &["add", "repair.txt"]);
            git(&fx.repo, &["commit", "-m", "admitted repair"]);
            let repair = fx.head();
            host.require_commands(&["test -f repair.txt"]);
            // Another writer moves the published branch after the repair commit.
            git(&fx.repo, &["push", "origin", BRANCH]);
            fx.commit("foreign.txt", "foreign\n");
            git(&fx.repo, &["reset", "--hard", &repair]);
            fx.script_checks(&["success"]);
            let remote_before = fx.remote_tip(BRANCH);
            assert_ne!(
                remote_before, fx.candidate,
                "{case}: the remote moved away from the authorized head"
            );
            let error = action(&host, "pr_complete", &auto_fix_input(&fx)).expect_err(case);
            let refusal = DeliveryRefusal::HeadChanged;
            assert_refusal(&error, refusal, case);
            assert!(
                error.to_string().contains("auto_fix_stopped:"),
                "{case}: {error}"
            );
            assert!(error.to_string().contains("moved away"), "{case}: {error}");
            assert_held_refusal(&error, refusal, case);
            assert_eq!(
                fx.remote_tip(BRANCH),
                remote_before,
                "{case}: the held repair pushes nothing"
            );
            assert!(
                repair_pushes(&host).is_empty(),
                "{case}: the held repair records no push"
            );
            assert_no_merge_or_landing(&fx, &host, TaskStatus::Review, case);
            assert_eq!(repair_attempts(&host).len(), 1, "{case}");
        },
    );
}

/// [ORB-32230] A conflicting pull request whose published branch moved away
/// from the completion checkpoint holds as `HeadChanged`, while an unrelated
/// fetch failure stays an unheld failure.
#[test]
fn conflicting_pr_moved_remote_holds_as_head_changed() {
    auto_fix_table(
        "auto_fix::conflicting_pr_moved_remote_holds_as_head_changed",
        "moved_remote fetch_failure",
        |case, row| {
            let (fx, host) = opened_review(row);
            fx.script_checks(&["dirty"]);
            let remote_before = if case == "moved_remote" {
                let moved = advance_remote_branch(&fx, BRANCH);
                // Provider metadata still reports the published head, so the
                // refresh's own ownership read is what observes the move.
                fx.script_heads(&[fx.candidate.as_str()], Some(fx.candidate.as_str()));
                moved
            } else {
                git(
                    &fx.repo,
                    &[
                        "remote",
                        "set-url",
                        "origin",
                        "/nonexistent-orbit-remote.git",
                    ],
                );
                fx.remote_tip(BRANCH)
            };
            let input = fx.complete_ungated_input();
            let error = action(&host, "pr_complete", &input).expect_err(case);
            if case == "moved_remote" {
                let refusal = DeliveryRefusal::HeadChanged;
                assert_refusal(&error, refusal, case);
                assert!(
                    error.to_string().contains("pr_complete:"),
                    "{case}: {error}"
                );
                assert!(error.to_string().contains("moved away"), "{case}: {error}");
                assert_held_refusal(&error, refusal, case);
            } else {
                assert!(
                    !matches!(&error, OrbitError::DeliveryRefused { .. }),
                    "{case}: an unrelated fetch failure stays unheld, got {error}"
                );
                assert!(error.to_string().contains("ls-remote"), "{case}: {error}");
            }
            assert_eq!(
                fx.remote_tip(BRANCH),
                remote_before,
                "{case}: the remote is untouched"
            );
            assert_no_merge_or_landing(&fx, &host, TaskStatus::Review, case);
        },
    );
}

/// [ORB-23445] A repaired head adopted or published after the original
/// push checkpoint must be re-evaluated against `completion.hold` before
/// any merge: the original head changes only a safe file, while the
/// repaired candidate may add a held path.
#[test]
fn completion_hold_reevaluated_for_repaired_heads() {
    auto_fix_table(
        "auto_fix::completion_hold_reevaluated_for_repaired_heads",
        "published_held published_safe local_held local_safe",
        |case, row| {
            let (fx, host) = auto_fix_resume_fixture(row);
            let held = case.ends_with("held");
            let repair_file = if held {
                "risky/auth.rs"
            } else {
                "safe/repair.txt"
            };
            let repair = if case.starts_with("published") {
                let repair = fx.commit(repair_file, "repair\n");
                seed_auto_fix_history(
                    &host,
                    PR_AUTO_FIX_PUSHED_EVENT,
                    &PrAutoFixPush {
                        pr_number: PR_NUMBER.into(),
                        from_head_sha: fx.candidate.clone(),
                        to_head_sha: repair.clone(),
                        blocker: PrAutoFixBlocker::FailedChecks,
                        run_id: RUN_ID.into(),
                    },
                );
                git(&fx.repo, &["reset", "--hard", &fx.candidate]);
                repair
            } else {
                let path = fx.repo.join(repair_file);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(&path, "repair\n").unwrap();
                git(&fx.repo, &["add", repair_file]);
                git(&fx.repo, &["commit", "-m", "admitted local repair"]);
                host.require_commands(&[&format!("test -f {repair_file}")]);
                fx.head()
            };
            fx.script_checks(&["success"]);
            host.set_completion_hold_rules(vec![orbit_types::workflow::CompletionHoldRule {
                name: Some("risky-paths".into()),
                paths: vec!["risky/**".into()],
                ..Default::default()
            }]);
            let mut input = fx.complete_ungated_input();
            input["auto_fix"] = json!(true);
            let output = action_ok(&host, "pr_complete", &input);
            if held {
                assert_eq!(output["held_task_ids"], json!([TASK_ID]), "{case}");
                assert_eq!(output["completed_task_ids"], json!([]), "{case}");
                assert_eq!(output["completion_hold"]["rule"], "risky-paths", "{case}");
                assert_eq!(output["completion_hold"]["pattern"], "risky/**", "{case}");
                assert_eq!(
                    output["completion_hold"]["matched"], "risky/auth.rs",
                    "{case}"
                );
                assert!(
                    host.history(TASK_ID)
                        .iter()
                        .any(|entry| entry.event == orbit_types::workflow::COMPLETION_HELD_EVENT),
                    "{case}: hold must be recorded"
                );
                assert_no_merge_or_landing(&fx, &host, TaskStatus::Review, case);
            } else {
                assert_eq!(output["completed_task_ids"], json!([TASK_ID]), "{case}");
                assert_eq!(fx.merge_requests(), squash(&repair), "{case}");
                assert_eq!(host.status(TASK_ID), TaskStatus::Done, "{case}");
            }
        },
    );
}

/// A recorded hold stays the outcome when the auto-fix watch of the held pull
/// request fails: the error is reported after it. A repair handoff still fails
/// the step, so the repair runs, and names the hold first.
#[test]
fn completion_hold_outlasts_a_failed_watch() {
    auto_fix_table(
        "auto_fix::completion_hold_outlasts_a_failed_watch",
        "draft closed repair watched unwatched unheld_draft",
        |case, row| {
            // The repair row needs a candidate with readable failed-check logs.
            let (fx, host, changed) = if case == "repair" {
                let (fx, host) = docs_only_pr(row);
                let log = "error: source failure\n --> src/contract:1:1\n";
                plant_head_and_base_ci(&fx, log, ("success", log));
                fx.script_checks(&["failure"]);
                (fx, host, "README.md")
            } else {
                let (fx, host) = opened_review(row);
                (fx, host, FEATURE)
            };
            match case {
                "draft" | "unheld_draft" => {
                    fx.script_checks(&["success"]);
                    fs::write(fx.forge.join("pr-draft"), "").unwrap();
                }
                "closed" => fx.script_checks(&["closed"]),
                "watched" | "unwatched" => fx.script_checks(&["success"]),
                _ => {}
            }
            if case != "unheld_draft" {
                host.set_completion_hold_rules(vec![orbit_types::workflow::CompletionHoldRule {
                    name: Some("changed-paths".into()),
                    paths: vec![changed.into()],
                    ..Default::default()
                }]);
            }
            let mut input = fx.complete_ungated_input();
            input["auto_fix"] = json!(case != "unwatched");
            let result = action(&host, "pr_complete", &input);
            match case {
                "unheld_draft" => {
                    assert_refusal(
                        &result.unwrap_err(),
                        DeliveryRefusal::PullRequestDraft,
                        case,
                    );
                }
                "repair" => {
                    let message = result.unwrap_err().to_string();
                    assert!(is_check_repair(&message), "{case}: {message}");
                    let hold = message.find("(rule changed-paths)").expect(case);
                    let repair = message.find("pr_auto_fix_check_repair").expect(case);
                    assert!(hold < repair, "{case}: {message}");
                    assert_eq!(repair_attempts(&host).len(), 1, "{case}");
                }
                _ => {
                    let output = result.expect(case);
                    assert_eq!(output["held_task_ids"], json!([TASK_ID]), "{case}");
                    assert_eq!(output["completed_task_ids"], json!([]), "{case}");
                    assert_eq!(output["completion_hold"]["rule"], "changed-paths", "{case}");
                    assert_eq!(output["completion_hold"]["matched"], FEATURE, "{case}");
                    assert_eq!(output["merge"]["merged"], false, "{case}");
                    let code = match case {
                        "draft" => Some(DeliveryRefusal::PullRequestDraft.error_code()),
                        "closed" => Some(DeliveryRefusal::PullRequestClosed.error_code()),
                        _ => None,
                    };
                    let Some(code) = code else {
                        assert!(output.get("watch_error").is_none(), "{case}: {output}");
                        assert!(output.get("advice").is_none(), "{case}: {output}");
                        let reason = if case == "watched" {
                            "auto_fix_mergeable"
                        } else {
                            "completion_held"
                        };
                        assert_eq!(output["merge"]["reason"], reason, "{case}");
                        assert_no_merge_or_landing(&fx, &host, TaskStatus::Review, case);
                        return;
                    };
                    assert_eq!(output["watch_error"]["code"], code, "{case}: {output}");
                    let message = output["watch_error"]["message"].as_str().expect(case);
                    let advice = output["advice"].as_str().expect(case);
                    let decision = advice.find("A person must decide this hold").expect(case);
                    let failure = advice.find(message).expect(case);
                    assert!(decision < failure, "{case}: {advice}");
                }
            }
            assert_no_merge_or_landing(&fx, &host, TaskStatus::Review, case);
        },
    );
}

/// A hold covers only a watch that ends in a typed delivery refusal or a
/// timeout. A refusal, a failed validation and a lost push of a repair that
/// the watch publishes still fail the step and name themselves.
#[test]
fn completion_hold_does_not_cover_a_refused_repair() {
    auto_fix_table(
        "auto_fix::completion_hold_does_not_cover_a_refused_repair",
        "required_dirty required_revision validation_failed push_drift",
        |case, row| {
            let (fx, host) = auto_fix_resume_fixture(row);
            host.set_completion_hold_rules(vec![orbit_types::workflow::CompletionHoldRule {
                name: Some("changed-paths".into()),
                paths: vec![FEATURE.into()],
                ..Default::default()
            }]);
            fs::write(fx.repo.join("repair.txt"), "repair\n").unwrap();
            git(&fx.repo, &["add", "repair.txt"]);
            git(&fx.repo, &["commit", "-m", "admitted repair"]);
            let expected = repair_validation_case(&fx, &host, case).unwrap_or("23");
            fx.script_checks(&["success"]);
            let remote_before = fx.remote_tip(BRANCH);
            let mut input = auto_fix_input(&fx);
            input["completion"] = json!("done");
            let error = resume_completion(&fx, &host, input).expect_err(case);
            if case.starts_with("required_") {
                assert!(error.contains("policy denied"), "{case}: {error}");
            }
            assert!(error.contains(expected), "{case}: {error}");
            assert!(
                host.history(TASK_ID)
                    .iter()
                    .any(|entry| entry.event == orbit_types::workflow::COMPLETION_HELD_EVENT),
                "{case}: the hold is recorded before the watch"
            );
            assert_eq!(fx.remote_tip(BRANCH), remote_before, "{case}");
            assert_no_merge_or_landing(&fx, &host, TaskStatus::Review, case);
        },
    );
}

// CI API answers belong to the same bare-remote head read by the forge.
// Unlike a scripted green status, source_contract evaluates the published tree.
pub(super) fn ci_answer(host: &DeliveryHost, operation: &str, input: &Value) -> Option<Value> {
    let forge = host.repo.parent().unwrap().join("forge");
    let observed = || {
        let reads: usize = fs::read_to_string(forge.join("reads"))
            .unwrap_or_else(|_| "0".into())
            .trim()
            .parse()
            .unwrap();
        let script = fs::read_to_string(forge.join("checks")).unwrap();
        script
            .lines()
            .nth(reads.saturating_sub(1))
            .or_else(|| script.lines().last())
            .unwrap()
            .to_string()
    };
    let aggregate = host.scripted.lock().unwrap()["test_ci_repair"]["aggregate"]
        .as_str()
        .map(ToOwned::to_owned);
    if aggregate.as_deref() == Some("missing_owning_run") {
        host.tasks
            .lock()
            .unwrap()
            .get_mut(TASK_ID)
            .unwrap()
            .job_run_id = None;
    }
    let repair_mode = host.scripted.lock().unwrap()["test_ci_repair"]["mode"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    // The rerun attempt visible to the planner. A delayed rerun still shows
    // its original attempt on the first status read after the send and a
    // later attempt from the second read on; a plain red rerun has already
    // advanced when its send returns.
    let rerun_attempt = |forge: &std::path::Path, mode: &str| -> u64 {
        if let Some(attempt) = fs::read_to_string(forge.join("rerun-attempt"))
            .ok()
            .and_then(|value| value.trim().parse().ok())
        {
            return attempt;
        }
        if mode.starts_with("no_edit_delayed")
            && let Some(sent) = fs::read_to_string(forge.join("rerun-sent-reads"))
                .ok()
                .and_then(|value| value.trim().parse::<usize>().ok())
        {
            let reads = fs::read_to_string(forge.join("reads"))
                .ok()
                .and_then(|value| value.trim().parse::<usize>().ok())
                .unwrap_or(0);
            return if reads >= sent + 2 { 2 } else { 1 };
        }
        1
    };
    let contract = |commit: &str| git(&host.repo, &["show", &format!("{commit}:src/contract")]);
    match operation {
        "pr.required_checks" if input["policy_rest_only"] == true => Some(json!({
            "effective_rules": [],
            "classic_protection": {"absent": true},
        })),
        "pr.required_checks" => {
            let head = git(
                &host.repo,
                &["ls-remote", "origin", &format!("refs/heads/{BRANCH}")],
            );
            let head = head.split_whitespace().next().unwrap();
            let observed = observed();
            let status = if observed == "pending" {
                "IN_PROGRESS"
            } else {
                "COMPLETED"
            };
            let conclusion = if observed == "pending" {
                ""
            } else if observed == "success"
                || (observed == "source_contract" && contract(head) == "fixed")
            {
                "SUCCESS"
            } else {
                "FAILURE"
            };
            let nodes = match aggregate.as_deref() {
                // [ORB-16185] The provider app's aggregate is a required check
                // run outside any workflow; its analysis job passes.
                Some(aggregate) => {
                    let failed = if contract(head) == "fixed" {
                        "SUCCESS"
                    } else {
                        "FAILURE"
                    };
                    let mut nodes = vec![
                        json!({"__typename":"CheckRun","name":"CodeQL","isRequired":true,"status":"COMPLETED","conclusion":failed,
                            "databaseId":if aggregate == "missing_identity" { Value::Null } else { json!(7001) },
                            "checkSuite":{"app":{"databaseId":57789},"workflowRun":null}}),
                        json!({"__typename":"CheckRun","name":"Analyze (rust)","isRequired":true,"status":"COMPLETED","conclusion":"SUCCESS",
                            "databaseId":7002,"checkSuite":{"app":{"databaseId":15368},"workflowRun":{"workflow":{"name":"CodeQL"}}}}),
                    ];
                    if aggregate == "mixed" {
                        nodes.push(json!({"name":"test","isRequired":true,"status":"COMPLETED","conclusion":failed}));
                    }
                    nodes
                }
                None => vec![
                    json!({"name":"test","isRequired":true,"status":status,"conclusion":conclusion}),
                ],
            };
            let base = git(
                &host.repo,
                &["ls-remote", "origin", &format!("refs/heads/{BASE}")],
            );
            let base = base.split_whitespace().next().unwrap_or_default();
            Some(json!({"pull_request":{"headRefOid":head,"baseRefName":BASE,
                "baseRef":{"target":{"oid":base}},
                "commits":{"nodes":[{"commit":{
                "oid":head,
                "statusCheckRollup":{"contexts":{"pageInfo":{"hasNextPage":false},"nodes":nodes}}
            }}]}}}))
        }
        "ci.commit_jobs" => {
            let commit = input["commit"].as_str().unwrap();
            if repair_mode == "no_edit_base_missing_fork"
                && forge.join("rerun-attempt").exists()
                && input["latest_push_branch"].is_string()
                && commit != git(&host.repo, &["rev-parse", BASE])
            {
                return Some(json!({"jobs":[]}));
            }
            // The base tip's own job stays green here. A shared source file is
            // still a candidate failure; a base whose job fails the same way
            // is planted through the substitute `gh`.
            let contents = if commit == git(&host.repo, &["rev-parse", BASE]) {
                "fixed".to_string()
            } else {
                contract(commit)
            };
            let run = fs::read_to_string(forge.join("rerun-run-id"))
                .ok()
                .and_then(|value| value.trim().parse().ok())
                .unwrap_or_else(|| u64::from_str_radix(&commit[..12], 16).unwrap());
            let attempt = rerun_attempt(&forge, &repair_mode);
            if repair_mode == "no_edit_delayed_green"
                && attempt == 1
                && forge.join("rerun-sent-reads").exists()
            {
                // The original attempt was observed after the send; the
                // later rerun attempt passes on the next status read.
                fs::write(forge.join("checks"), "success\n").unwrap();
            }
            let test = json!({"name":"test","workflow":"CI","status":"completed","conclusion":if contents == "fixed" {"success"} else {"failure"},"run_id":run,"job_id":run+1,"run_attempt":attempt,"failed_step":"source contract"});
            let jobs = match aggregate.as_deref() {
                Some(aggregate) => {
                    let mut jobs = vec![
                        json!({"name":"Analyze (rust)","workflow":"CodeQL","conclusion":"success","run_id":run+2,"job_id":run+3,"failed_step":null}),
                    ];
                    if aggregate == "mixed" {
                        jobs.push(test);
                    }
                    jobs
                }
                None => vec![test],
            };
            Some(json!({"jobs":jobs}))
        }

        "ci.job_log" => Some(
            json!({"log":"error: src/contract: expected fixed, found broken\nsource contract failed"}),
        ),
        // The no-edit rerun's authenticated plan, echoing the exact roots
        // the planner classified from the jobs and logs above.
        "ci.rerun_plan" if repair_mode.starts_with("no_edit") => Some(json!({"plan":{
            "schema_version":1, "repository":"orbit/test", "repository_id":500,
            "pr_number":input["pr"], "head_sha":input["head_sha"],
            "head_branch":input["head_branch"], "base_branch":input["base_branch"],
            "accepted_base":input["accepted_base"], "run_id":input["run_id"],
            "run_attempt":rerun_attempt(&forge, &repair_mode), "workflow_id":900, "roots":input["roots"],
            "failed_jobs":[{"id":input["roots"][0]["job_id"]}],
            "authentication":{},
        }})),
        // Sending the rerun flips the forge's checks only on the green row;
        // the red row's rerun concludes with the same source-contract failure.
        "ci.rerun_failed" if repair_mode.starts_with("no_edit") => {
            if repair_mode.starts_with("no_edit_base_") {
                // [ORB-26860] The rerun fails again, and meanwhile the base
                // branch lands the fix the head lacks.
                fs::write(forge.join("rerun-attempt"), "2\n").unwrap();
                let mut files = vec![("src/contract", "fixed\n")];
                if repair_mode == "no_edit_base_conflict" {
                    files.push(("README.md", "the base rewrites the readme\n"));
                }
                land_base_fix(&host.repo, &files);
            } else if repair_mode == "no_edit_green" {
                fs::write(forge.join("checks"), "success\n").unwrap();
            } else if repair_mode == "no_edit_red" {
                fs::write(forge.join("rerun-attempt"), "2\n").unwrap();
            } else if repair_mode.starts_with("no_edit_delayed") {
                let reads = fs::read_to_string(forge.join("reads")).unwrap_or_else(|_| "0".into());
                fs::write(
                    forge.join("rerun-sent-reads"),
                    format!("{}\n", reads.trim()),
                )
                .unwrap();
            } else if repair_mode == "no_edit_replacement_run" {
                let run = input["run_id"]
                    .as_u64()
                    .or_else(|| input["run_id"].as_str().and_then(|text| text.parse().ok()))
                    .unwrap();
                fs::write(forge.join("rerun-run-id"), format!("{}\n", run + 1000)).unwrap();
            }
            Some(json!({"stdout":"", "stderr":""}))
        }
        "ci.check_annotations" => {
            let aggregate = aggregate.unwrap_or_default();
            let head = input["head_sha"].as_str().unwrap();
            assert_eq!(
                (
                    &input["name"],
                    &input["check_run_id"],
                    &input["app_id"],
                    &input["pr"]
                ),
                (
                    &json!("CodeQL"),
                    &json!(7001),
                    &json!(57789),
                    &json!(PR_NUMBER)
                ),
                "the read names the identities of the head-bound required-check read"
            );
            let path = match aggregate.as_str() {
                "workflow_path" => ".github/workflows/ci.yml",
                "escape" => "../outside/src/contract",
                _ => "src/contract",
            };
            let blob_head = if aggregate == "stale" {
                "0".repeat(40)
            } else {
                head.to_string()
            };
            Some(json!({
                "repository": "orbit/test", "repository_id": 500, "pr": 42, "head_sha": head,
                "base_ref": BASE,
                "check_run": {"id": 7001, "name": "CodeQL", "conclusion": "failure",
                    "app_id": if aggregate == "foreign_app" { 99 } else { 57789 },
                    "annotations_count": 1},
                "annotations": [{
                    "path": path,
                    "blob_href": format!("https://github.com/orbit/test/blob/{blob_head}/{path}"),
                    "start_line": 1, "end_line": 1,
                    "annotation_level": if aggregate == "no_failure" { "warning" } else { "failure" },
                    "title": "Contract violation",
                    "message": "src/contract must read fixed\nit reads broken",
                }],
            }))
        }
        _ => None,
    }
}

/// [ORB-26860] Land a base commit writing `files` while the worktree stays on
/// the candidate branch: a private index builds the tree, then the local and
/// remote base refs advance to it.
fn land_base_fix(repo: &std::path::Path, files: &[(&str, &str)]) {
    let index = repo.join(".git/orbit-base-fix-index");
    let blob_file = repo.join(".git/orbit-base-fix-blob");
    let run = |args: &[&str]| -> String {
        let output = std::process::Command::new("git")
            .current_dir(repo)
            .env("GIT_INDEX_FILE", &index)
            .env("GIT_AUTHOR_NAME", "Base")
            .env("GIT_AUTHOR_EMAIL", "base@example.invalid")
            .env("GIT_COMMITTER_NAME", "Base")
            .env("GIT_COMMITTER_EMAIL", "base@example.invalid")
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    };
    let parent = run(&["rev-parse", BASE]);
    run(&["read-tree", &parent]);
    for (path, contents) in files {
        fs::write(&blob_file, contents).unwrap();
        let blob = run(&["hash-object", "-w", blob_file.to_str().unwrap()]);
        run(&[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("100644,{blob},{path}"),
        ]);
    }
    let tree = run(&["write-tree"]);
    let commit = run(&[
        "commit-tree",
        &tree,
        "-p",
        &parent,
        "-m",
        "base fixes the shared source contract",
    ]);
    run(&[
        "update-ref",
        &format!("refs/heads/{BASE}"),
        &commit,
        &parent,
    ]);
    run(&["push", "origin", &format!("{commit}:refs/heads/{BASE}")]);
    fs::remove_file(&index).unwrap();
    fs::remove_file(&blob_file).unwrap();
}

/// [ORB-26860] The forge's `update-branch` over the substitute remote: merge
/// the base tip into the pull request head as one merge commit, answering a
/// conflict with its paths and changing nothing. Every call is recorded.
pub(super) fn refresh_pull_request(
    host: &DeliveryHost,
    request: &orbit_types::workflow::DeliveryRefreshRequest,
) -> Result<orbit_types::workflow::PullRequestRefreshOutcome, orbit_common::OrbitError> {
    use orbit_types::workflow::PullRequestRefreshOutcome;
    host.scripted_inputs
        .lock()
        .unwrap()
        .entry("refresh_delivery_pull_request".into())
        .or_insert_with(|| json!([]))
        .as_array_mut()
        .unwrap()
        .push(json!({
            "pr_number": request.pr_number,
            "head_branch": request.head_branch,
            "base_branch": request.base_branch,
            "expected_head_sha": request.expected_head_sha,
        }));
    let remote = host.repo.parent().unwrap().join("forge/remote.git");
    let bare = |args: &[&str]| {
        std::process::Command::new("git")
            .arg(format!("--git-dir={}", remote.display()))
            .env("GIT_AUTHOR_NAME", "Forge")
            .env("GIT_AUTHOR_EMAIL", "forge@example.invalid")
            .env("GIT_COMMITTER_NAME", "Forge")
            .env("GIT_COMMITTER_EMAIL", "forge@example.invalid")
            .args(args)
            .output()
            .unwrap()
    };
    let text = |output: std::process::Output| String::from_utf8(output.stdout).unwrap();
    let head_ref = format!("refs/heads/{}", request.head_branch);
    let head = text(bare(&["rev-parse", &head_ref])).trim().to_string();
    if head != request.expected_head_sha {
        return Ok(PullRequestRefreshOutcome::Refused {
            reason: format!("head moved to {head}"),
        });
    }
    let base = text(bare(&[
        "rev-parse",
        &format!("refs/heads/{}", request.base_branch),
    ]))
    .trim()
    .to_string();
    if bare(&["merge-base", "--is-ancestor", &base, &head])
        .status
        .success()
    {
        return Ok(PullRequestRefreshOutcome::AlreadyUpToDate { head_sha: head });
    }
    let merged = bare(&[
        "merge-tree",
        "--write-tree",
        "--name-only",
        "-z",
        "--no-messages",
        &head,
        &base,
    ]);
    let clean = merged.status.success();
    let output = text(merged);
    let mut fields = output.split('\0').filter(|field| !field.is_empty());
    let tree = fields.next().unwrap().trim().to_string();
    if !clean {
        return Ok(PullRequestRefreshOutcome::Conflicting {
            conflicting_paths: fields.map(ToOwned::to_owned).collect(),
            reason: format!("merging {base} into {head} conflicts"),
        });
    }
    let commit = text(bare(&[
        "commit-tree",
        &tree,
        "-p",
        &head,
        "-p",
        &base,
        "-m",
        "Merge the base branch into the pull request",
    ]))
    .trim()
    .to_string();
    assert!(
        bare(&["update-ref", &head_ref, &commit, &head])
            .status
            .success()
    );
    Ok(PullRequestRefreshOutcome::Updated { head_sha: commit })
}

/// The refreshes the run asked the host for, in order.
fn refresh_calls(host: &DeliveryHost) -> Vec<Value> {
    host.scripted_inputs
        .lock()
        .unwrap()
        .get("refresh_delivery_pull_request")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

pub(super) fn perform_ci_repair(
    host: &DeliveryHost,
    input: &Value,
) -> Result<Value, DispatchError> {
    let mode = host.scripted.lock().unwrap()["test_ci_repair"]["mode"]
        .as_str()
        .unwrap()
        .to_string();
    host.scripted_inputs
        .lock()
        .unwrap()
        .insert("test_ci_repair".into(), input.clone());
    let error = input["error_message"].as_str().unwrap();
    assert!(is_check_repair(error), "{mode}: {error}");
    if mode == "recovery_fails" {
        // The recovery activity is dispatched and returns an unsuccessful outcome.
        return Err(DispatchError::DeterministicActionFailed {
            action: "test_ci_repair".into(),
            message: "scripted check repair failed".into(),
        });
    }
    if mode.starts_with("no_edit") {
        // The failure is not the candidate's: no edit, no scope record.
        return Ok(json!({"summary":"failure is not caused by the candidate; no edit"}));
    }
    if mode == "one_char_modified" {
        fs::write(host.repo.join("x"), "changed\n").unwrap();
        return Ok(json!({"summary":"edit one-character tracked file without a scope record"}));
    }
    if mode == "one_char_deleted" {
        fs::remove_file(host.repo.join("x")).unwrap();
        return Ok(json!({"summary":"delete one-character tracked file without a scope record"}));
    }
    if mode == "one_char_moved_to_scratch" {
        // Git reports ` R .orbit/x` with `x` as its source: only the worktree
        // column marks the rename.
        fs::create_dir_all(host.repo.join(".orbit")).unwrap();
        fs::rename(host.repo.join("x"), host.repo.join(".orbit/x")).unwrap();
        git(&host.repo, &["add", "-f", "-N", ".orbit/x"]);
        return Ok(json!({"summary":"move one-character tracked file without a scope record"}));
    }
    let report = error
        .split("before writing retry, write ")
        .nth(1)
        .and_then(|tail| tail.split_whitespace().next())
        .unwrap_or(".orbit/tmp/baseline-scope.json");
    let head = git(&host.repo, &["rev-parse", "HEAD"]);
    fs::write(host.repo.join("src/contract"), "fixed\n").unwrap();
    let mut paths = vec![
        json!({"path":"src/contract","reason":"fix the source contract named by the evidenced CI job"}),
    ];
    if mode == "unrelated" {
        fs::write(host.repo.join("unrelated.txt"), "unrelated work\n").unwrap();
    } else if mode == "workflow" {
        fs::create_dir_all(host.repo.join(".github/workflows")).unwrap();
        fs::write(host.repo.join(".github/workflows/ci.yml"), "weakened\n").unwrap();
        paths.push(json!({"path":".github/workflows/ci.yml","reason":"bypass check"}));
    }
    fs::create_dir_all(host.repo.join(".orbit/tmp")).unwrap();
    if mode != "missing" {
        fs::write(
            host.repo.join(report),
            serde_json::to_vec(&json!({
                "schema_version":1, "run_id":input["run_id"],
                "failed_head":if mode == "stale" { "stale" } else { &head },
                "cause":"shared-base src/contract violates the required source contract",
                "paths":paths,
            }))
            .unwrap(),
        )
        .unwrap();
    }
    if mode == "remote_moved" {
        // Another writer advances the published branch while recovery edits locally.
        let foreign = git(
            &host.repo,
            &["commit-tree", "HEAD^{tree}", "-p", &head, "-m", "foreign"],
        );
        git(
            &host.repo,
            &["push", "origin", &format!("{foreign}:refs/heads/{BRANCH}")],
        );
    }
    Ok(json!({"summary":"repair the shared-base source contract"}))
}

#[test]
fn docs_only_auto_fix_repairs_shared_source_and_watches_published_green_head() {
    auto_fix_table(
        "auto_fix::docs_only_auto_fix_repairs_shared_source_and_watches_published_green_head",
        "unrelated repair landed reviewed landed_reviewed budget review_required missing stale workflow remote_moved validation_failed",
        |mode, row| {
            let (fx, host) = docs_only_pr(row);
            assert_eq!(
                git(
                    &fx.repo,
                    &["diff", "--name-only", &fx.base_sha, &fx.candidate]
                ),
                "README.md",
            );
            host.script("test_ci_repair", json!({"mode":mode}));
            let validation = if mode == "validation_failed" {
                "exit 23"
            } else {
                "test \"$(cat src/contract)\" = fixed"
            };
            script_source_contract_checks(&fx, &host, "source_contract", validation);
            if matches!(mode, "landed" | "landed_reviewed") {
                fx.commit_on_base("src/contract", "fixed\n");
            }
            let mut input = auto_fix_input(&fx);
            if matches!(mode, "reviewed" | "landed_reviewed") {
                input["reviewed_head_sha"] = json!(fx.candidate);
                input["re_review_on_conflict"] = json!(true);
                host.script(
                    "test_checkpoint",
                    json!({"phase":"commit","reviewed_head_sha":fx.candidate}),
                );
            }
            if mode == "review_required" {
                fx.script_checks(&["review_required"]);
            }
            if mode == "budget" {
                seed_spent(&host, 1, PrAutoFixBlocker::FailedChecks, RUN_ID);
            }
            if matches!(mode, "unrelated" | "repair") {
                host.script_step_recovery_decision(
                    orbit_engine::StepRecoveryDecisionRead::Verified {
                        verdict: orbit_engine::StepRecoveryVerdict::Retry,
                        reason: Some("fixed the source contract".into()),
                        blocker: None,
                    },
                );
            }
            let written = host.tasks.lock().unwrap()[TASK_ID]
                .execution_summary
                .clone();
            let (outcome, events) = run_repair_job_with_audit(&host, input);
            let recorded = host.tasks.lock().unwrap()[TASK_ID]
                .execution_summary
                .clone();
            if fx.head() == fx.candidate || matches!(mode, "landed" | "landed_reviewed") {
                assert_eq!(recorded, written, "{mode}: no repair commit, no entry");
            } else {
                let entry = recorded
                    .strip_prefix(&written)
                    .expect("the implementer's text is unchanged");
                assert_eq!(entry.matches("## Repair ").count(), 1, "{mode}: {entry}");
                for fact in [
                    format!("Run `{RUN_ID}` repaired the failed step `complete_pr`"),
                    format!("in commit `{}`", fx.head()),
                    "earlier claims about them may no longer hold".to_string(),
                    "- `src/contract`".to_string(),
                ] {
                    assert!(entry.contains(&fact), "{mode}: {fact}: {entry}");
                }
            }
            if matches!(mode, "unrelated" | "repair") {
                let decision = events
                    .iter()
                    .find_map(|event| {
                        match &event.kind {
                    orbit_types::workflow::activity_job::V2AuditEventKind::StepRecoveryAttempted {
                        decision: Some(decision), ..
                    } => Some(decision),
                    _ => None,
                }
                    })
                    .expect("recovery decision recorded");
                assert_eq!(decision.status, "verified", "{mode}");
                assert_eq!(decision.verdict.as_deref(), Some("retry"), "{mode}");
                assert_eq!(decision.retry_admitted, mode == "repair", "{mode}");
                let retried = events.iter().any(|event| matches!(
                    event.kind,
                    orbit_types::workflow::activity_job::V2AuditEventKind::StepPostRecoveryAttempt { .. }
                ));
                assert_eq!(retried, mode == "repair", "{mode}");
            }
            if matches!(mode, "repair" | "landed") {
                let result = outcome.expect(mode);
                assert!(result.success, "{result:?}");
                let head = fx.head();
                assert_green_repair_published(
                    &fx,
                    &host,
                    &result.pipeline["complete_pr"]["merge"],
                    &head,
                    mode,
                );
                if mode == "repair" {
                    let evidence =
                        host.validation_log(TASK_ID, &format!("auto-fix/{RUN_ID}/{head}.json"));
                    assert_eq!(evidence["changed_paths"], json!(["src/contract"]));
                    assert_eq!(evidence["failed_head"], fx.candidate);
                    assert_eq!(evidence["repair_head"], head);
                    assert_eq!(host.widenings().last().unwrap().3, vec!["src/contract"]);
                } else {
                    let evidence = host.validation_log(
                        TASK_ID,
                        &format!("auto-fix/{RUN_ID}/landed-{}.json", fx.candidate),
                    );
                    assert_eq!(evidence["failed_head"], fx.candidate);
                    assert!(
                        !host
                            .scripted_inputs
                            .lock()
                            .unwrap()
                            .contains_key("test_ci_repair"),
                        "landed repair is adopted without duplicate agent edits"
                    );
                    assert_eq!(
                        git(&fx.repo, &["diff", "--name-only", BASE, "HEAD"]),
                        "README.md"
                    );
                }
            } else if matches!(mode, "reviewed" | "landed_reviewed") {
                let result = outcome.expect(mode);
                assert!(result.success, "{result:?}");
                assert_eq!(result.pipeline["complete_pr"]["re_review_required"], true);
                assert_eq!(
                    fx.remote_tip(BRANCH),
                    fx.candidate,
                    "review precedes publication"
                );
                assert_ne!(fx.head(), fx.candidate);
            } else {
                let error = failed_job_message(outcome, mode);
                let expected = match mode {
                    "unrelated" => "unexplained_paths",
                    "remote_moved" => "moved away",
                    "validation_failed" => "23",
                    "budget" => "auto_fix_budget_exhausted",
                    "review_required" => "REVIEW_REQUIRED",
                    _ => "CI repair scope",
                };
                assert!(error.contains(expected), "{mode}: {error}");
                if mode == "missing" {
                    assert!(
                        error.contains("wrote no scope record")
                            && !error.contains("No such file or directory"),
                        "an edit with no scope record refuses in words, not as an OS error: {error}"
                    );
                }
                if matches!(mode, "budget" | "review_required") {
                    assert!(
                        !host
                            .scripted_inputs
                            .lock()
                            .unwrap()
                            .contains_key("test_ci_repair")
                    );
                }
                if mode != "remote_moved" {
                    assert_eq!(fx.remote_tip(BRANCH), fx.candidate, "{mode}");
                }
                if !matches!(mode, "remote_moved" | "validation_failed") {
                    assert_eq!(
                        fx.head(),
                        fx.candidate,
                        "scope refusal precedes commit: {mode}"
                    );
                }
            }
            assert_eq!(
                repair_attempts(&host).len(),
                if mode == "budget" {
                    3
                } else if matches!(mode, "review_required" | "landed" | "landed_reviewed") {
                    0
                } else {
                    1
                }
            );
            assert_no_merge_or_landing(&fx, &host, TaskStatus::Review, mode);
        },
    );
}

/// A check repair that modifies, deletes or moves into `.orbit/` the tracked
/// one-character file `x` and writes no scope record is refused as an
/// unexplained edit: no no-edit history, no rerun and no commit.
#[test]
fn missing_scope_one_char_check_repair_is_refused_as_unexplained_edit() {
    auto_fix_table(
        "auto_fix::missing_scope_one_char_check_repair_is_refused_as_unexplained_edit",
        "one_char_modified one_char_deleted one_char_moved_to_scratch",
        |mode, row| {
            let (fx, host) = one_char_pr(row);
            host.script("test_ci_repair", json!({"mode":mode}));
            script_source_contract_repair(&fx, &host);
            let outcome = run_repair_job(&host, auto_fix_input(&fx));
            let error = failed_job_message(outcome, mode);
            assert!(error.contains("wrote no scope record"), "{mode}: {error}");
            let history = host.history(TASK_ID);
            assert!(
                !history.iter().any(|entry| {
                    entry.event == orbit_types::workflow::PR_AUTO_FIX_NO_EDIT_RERUN_EVENT
                }),
                "{mode}: an unexplained one-character edit records no no-edit rerun"
            );
            assert_eq!(
                rerun_count(&host),
                0,
                "{mode}: an unexplained one-character edit sends no rerun"
            );
            assert_eq!(repair_attempts(&host).len(), 1, "{mode}");
            assert_candidate_head_unchanged(&fx, mode);
            assert_no_merge_or_landing(&fx, &host, TaskStatus::Review, mode);
        },
    );
}

/// A check repair that makes no edit and writes no scope record reruns the
/// failed checks once on the unchanged head instead of blocking. A green
/// rerun clears the head; a red rerun stops in words. The delayed rows keep
/// showing the original failed attempt on the first read after the send:
/// that observation alone must not stop, resend or admit another repair,
/// and only the later attempt's result decides. The spent repair attempt
/// and the one recorded rerun bound every row.
#[test]
fn no_edit_check_repair_reruns_failed_checks_once() {
    auto_fix_table(
        "auto_fix::no_edit_check_repair_reruns_failed_checks_once",
        "no_edit_green no_edit_red no_edit_delayed_green no_edit_delayed_red",
        |mode, row| {
            let (fx, host) = docs_only_pr(row);
            host.script("test_ci_repair", json!({"mode":mode}));
            if mode.contains("red") {
                host.script(
                    "ci.job_log",
                    json!({"log":"test contracts::flaky_smoke ... FAILED\n"}),
                );
            }
            script_source_contract_repair(&fx, &host);
            let outcome = run_repair_job(&host, auto_fix_input(&fx));
            let history = host.history(TASK_ID);
            let reruns = rerun_count(&host);
            assert!(
                history.iter().any(|entry| {
                    entry.event == orbit_types::workflow::PR_AUTO_FIX_NO_EDIT_RERUN_EVENT
                }),
                "{mode}: the no-edit repair is recorded"
            );
            assert_eq!(reruns, 1, "{mode}: exactly one rerun is sent");
            assert_eq!(repair_attempts(&host).len(), 1, "{mode}");
            assert!(
                refresh_calls(&host).is_empty(),
                "{mode}: a failure the base never fixed asks for no base refresh"
            );
            assert_candidate_head_unchanged(&fx, mode);
            if mode.contains("green") {
                let result = outcome.expect(mode);
                assert!(result.success, "{result:?}");
                assert_eq!(
                    result.pipeline["complete_pr"]["merge"]["reason"], "auto_fix_mergeable",
                    "{mode}"
                );
                assert_eq!(
                    result.pipeline["complete_pr"]["merge"]["head_sha"], fx.candidate,
                    "{mode}: the green rerun clears the unchanged head"
                );
            } else {
                let message = repair_dispatched_message(outcome, mode);
                assert!(
                    message.contains("made no edit and wrote no scope record")
                        && message.contains("rerun")
                        && message.contains("failed again")
                        && message.contains("CI / test")
                        && message.contains("contracts::flaky_smoke")
                        && message.contains("not refreshed to its base tip"),
                    "{mode}: {message}"
                );
                assert!(
                    !message.contains("No such file or directory"),
                    "{mode}: {message}"
                );
                assert_no_merge_or_landing(&fx, &host, TaskStatus::Review, mode);
            }
        },
    );
}

/// [ORB-26860] After the no-edit repair's one rerun fails again on a failure
/// the base branch has since fixed, the run refreshes its pull request to the
/// base tip once and lands the refreshed head: a merge commit carrying only
/// base commits, which settlement's merged-refresh proof accepts. A refresh
/// that would conflict is refused with its paths and the run holds with that
/// reason; a pull request whose one base update is already spent holds
/// without asking. Every row sends exactly the one ORB-26854 rerun, and the
/// refresh only follows its failure.
#[test]
fn no_edit_rerun_failure_inherited_from_a_fixed_base_refreshes_the_head_once() {
    auto_fix_table(
        "auto_fix::no_edit_rerun_failure_inherited_from_a_fixed_base_refreshes_the_head_once",
        "refreshed conflict spent missing_fork",
        |case, row| {
            let (fx, host) = docs_only_pr(row);
            let mode = if case == "conflict" {
                "no_edit_base_conflict"
            } else if case == "missing_fork" {
                "no_edit_base_missing_fork"
            } else {
                "no_edit_base_fixed"
            };
            host.script("test_ci_repair", json!({"mode":mode}));
            script_source_contract_repair(&fx, &host);
            if case == "spent" {
                // An earlier refresh of this head spent the PR's one base update.
                reserve_base_update(
                    &host,
                    &fx.candidate,
                    &fx.base_sha,
                    orbit_types::workflow::PR_BASE_INHERITED_REFRESH_CAUSE,
                );
            }
            let outcome = run_repair_to_done(&fx, &host);
            let history = host.history(TASK_ID);
            let rerun_at = history
                .iter()
                .position(|entry| entry.event == CI_CHECK_RERUN_EVENT);
            assert_eq!(
                rerun_count(&host),
                1,
                "{case}: exactly the one no-edit rerun is sent, never another: {outcome:?}"
            );
            assert_eq!(repair_attempts(&host).len(), 1, "{case}");
            let refreshes = refresh_calls(&host);
            if case == "refreshed" {
                let result = outcome.expect(case);
                assert!(result.success, "{case}: {result:?}");
                assert_eq!(refreshes.len(), 1, "{case}: one refresh per head");
                assert_eq!(refreshes[0]["expected_head_sha"], fx.candidate, "{case}");
                let reserved_at = history.iter().position(|entry| {
                    entry.event == PR_BASE_UPDATE_RESERVED_EVENT
                        && entry.note.as_deref().is_some_and(|note| {
                            note.contains(orbit_types::workflow::PR_BASE_INHERITED_REFRESH_CAUSE)
                        })
                });
                assert!(
                    rerun_at.is_some() && reserved_at.is_some() && rerun_at < reserved_at,
                    "{case}: the refresh is reserved only after the rerun"
                );
                let forge = fx.repo.parent().unwrap().join("forge");
                let refreshed = fs::read_to_string(forge.join("merged-head"))
                    .unwrap()
                    .trim()
                    .to_string();
                let landed = fs::read_to_string(forge.join("merged"))
                    .unwrap()
                    .trim()
                    .to_string();
                git(&fx.repo, &["fetch", "--quiet", "origin", BASE]);
                let parents = git(&fx.repo, &["rev-list", "--parents", "-n", "1", &refreshed]);
                let parents: Vec<&str> = parents.split_whitespace().skip(1).collect();
                assert_eq!(parents.len(), 2, "{case}: one merge commit");
                assert_eq!(
                    parents[0], fx.candidate,
                    "{case}: candidate is the first parent"
                );
                let landed_onto = git(&fx.repo, &["rev-parse", &format!("{landed}^")]);
                assert_eq!(
                    git(
                        &fx.repo,
                        &["rev-list", &refreshed, "--not", &fx.candidate, &landed_onto]
                    ),
                    refreshed,
                    "{case}: past the candidate, the head carries only base commits"
                );
                assert!(
                    fx.merge_requests()
                        .iter()
                        .any(|request| request.contains(&format!("sha={refreshed}"))),
                    "{case}: the merge is conditioned on the refreshed head: {:?}",
                    fx.merge_requests()
                );
                orbit_engine::verify_merged_base_refresh(
                    &orbit_common::Env::capture(),
                    &fx.repo,
                    &orbit_engine::MergedBaseRefresh {
                        published_head: &fx.candidate,
                        merged_head: &refreshed,
                        source_branch: BRANCH,
                        landing_branch: BASE,
                        pull_request: 42,
                        merge_commit: &landed,
                    },
                )
                .unwrap_or_else(|error| panic!("{case}: settle-merged refuses: {error}"));
                assert_eq!(host.status(TASK_ID), TaskStatus::Done, "{case}");
                return;
            }
            let message = repair_dispatched_message(outcome, case);
            assert!(
                message.contains("failed again") && message.contains("not refreshed"),
                "{case}: {message}"
            );
            if case == "conflict" {
                assert_eq!(refreshes.len(), 1, "{case}");
                assert!(
                    message.contains("conflicting paths: README.md"),
                    "{case}: {message}"
                );
            } else if case == "missing_fork" {
                assert!(
                    refreshes.is_empty(),
                    "{case}: no refresh without fork evidence"
                );
                assert!(
                    !history
                        .iter()
                        .any(|entry| entry.event == PR_BASE_UPDATE_RESERVED_EVENT),
                    "{case}: no base update reserved"
                );
            } else {
                assert!(
                    refreshes.is_empty(),
                    "{case}: a spent head asks for no refresh"
                );
                assert!(
                    message.contains("already spent its one base update"),
                    "{case}: {message}"
                );
            }
            assert_candidate_head_unchanged(&fx, case);
            assert_no_merge_or_landing(&fx, &host, TaskStatus::Review, case);
        },
    );
}

/// [ORB-27076] The forge reports BLOCKED while the no-edit rerun is sent;
/// the base then lands both the CI fix and an edit that conflicts with the
/// head, so it reports DIRTY beside the rerun's failed, authenticated result.
/// That head still takes the base-inherited refresh step: the refresh is
/// refused with its conflicting paths and the run holds as `RepairDispatched`
/// with the head unchanged. An ordinary DIRTY pull request with no failed
/// rerun of its own sends no rerun, asks for no refresh and keeps the
/// ordinary conflict handling.
#[test]
fn dirty_head_after_a_failed_no_edit_rerun_holds_with_the_conflicting_paths() {
    auto_fix_table(
        "auto_fix::dirty_head_after_a_failed_no_edit_rerun_holds_with_the_conflicting_paths",
        "failed_rerun ordinary_dirty",
        |case, row| {
            let (fx, host) = docs_only_pr(row);
            host.script(
                "test_ci_repair",
                json!({"mode": if case == "failed_rerun" { "no_edit_base_conflict" } else { "." }}),
            );
            script_source_contract_checks(&fx, &host, "source_contract_dirty", "true");
            if case == "ordinary_dirty" {
                land_base_fix(
                    &host.repo,
                    &[("README.md", "the base rewrites the readme\n")],
                );
            }
            let outcome = run_repair_to_done(&fx, &host);
            let reruns = rerun_count(&host);
            let refreshes = refresh_calls(&host);
            if case == "ordinary_dirty" {
                assert_eq!(
                    reruns, 0,
                    "{case}: no rerun without a repair that made no edit"
                );
                assert!(
                    refreshes.is_empty(),
                    "{case}: no base-inherited refresh without a failed rerun"
                );
                assert!(
                    !matches!(
                        &outcome,
                        Err(DispatchError::DeliveryRefused {
                            refusal: DeliveryRefusal::RepairDispatched,
                            ..
                        })
                    ),
                    "{case}: ordinary conflict handling, not the failed-rerun hold: {outcome:?}"
                );
                assert_no_merge_or_landing(&fx, &host, TaskStatus::Review, case);
                return;
            }
            assert_eq!(reruns, 1, "{case}: exactly the one no-edit rerun is sent");
            assert_eq!(repair_attempts(&host).len(), 1, "{case}");
            assert_eq!(refreshes.len(), 1, "{case}: one refresh per head");
            let message = repair_dispatched_message(outcome, case);
            assert!(
                message.contains("failed again")
                    && message.contains("conflicting paths: README.md")
                    && message.contains("the head is unchanged"),
                "{case}: {message}"
            );
            assert_candidate_head_unchanged(&fx, case);
            assert_no_merge_or_landing(&fx, &host, TaskStatus::Review, case);
        },
    );
}

#[test]
fn no_edit_check_repair_decision_slot_flake_lands_to_done_and_enforces_edit_guard() {
    auto_fix_table(
        "auto_fix::no_edit_check_repair_decision_slot_flake_lands_to_done_and_enforces_edit_guard",
        "not_recovered absent not_recovered_with_edit not_recovered_ledger_refused retry_ledger_refused",
        |case, row| {
            let (fx, host) = if case == "not_recovered_with_edit" {
                one_char_pr(row)
            } else {
                docs_only_pr(row)
            };
            let decision = match case {
                "absent" => orbit_engine::StepRecoveryDecisionRead::Absent,
                "not_recovered"
                | "not_recovered_with_edit"
                | "not_recovered_ledger_refused"
                | "retry_ledger_refused" => orbit_engine::StepRecoveryDecisionRead::Verified {
                    verdict: if case == "retry_ledger_refused" {
                        orbit_engine::StepRecoveryVerdict::Retry
                    } else {
                        orbit_engine::StepRecoveryVerdict::NotRecovered
                    },
                    reason: Some(
                        if case == "not_recovered_with_edit" {
                            "partial edit left behind"
                        } else {
                            "flake outside candidate"
                        }
                        .into(),
                    ),
                    blocker: None,
                },
                _ => unreachable!("{case}"),
            };
            host.script_step_recovery_decision(decision);
            if matches!(
                case,
                "not_recovered_ledger_refused" | "retry_ledger_refused"
            ) {
                *locked(&host.fail_history_events) =
                    vec![orbit_types::workflow::PR_AUTO_FIX_NO_EDIT_RERUN_EVENT.into()];
            }
            let mode = if case == "not_recovered_with_edit" {
                "one_char_modified"
            } else {
                "no_edit_green"
            };
            host.script("test_ci_repair", json!({"mode":mode}));
            script_source_contract_repair(&fx, &host);
            let mut input = auto_fix_input(&fx);
            input["completion"] = json!("done");
            let (outcome, events) = run_repair_job_with_audit(&host, input);
            assert_candidate_head_unchanged(&fx, case);
            assert_eq!(repair_attempts(&host).len(), 1, "{case}");
            let recovery_decision = events
                .iter()
                .find_map(|event| {
                    match &event.kind {
                    orbit_types::workflow::activity_job::V2AuditEventKind::StepRecoveryAttempted {
                        recovery_succeeded,
                        decision,
                        ..
                    } => {
                        assert!(recovery_succeeded, "{case}: recovery activity completed");
                        decision.clone()
                    }
                    _ => None,
                }
                })
                .unwrap_or_else(|| {
                    panic!("{case}: missing StepRecoveryAttempted decision in {events:?}")
                });
            let post_recovery_outcomes: Vec<&str> = events
                .iter()
                .filter_map(|event| {
                    match &event.kind {
                    orbit_types::workflow::activity_job::V2AuditEventKind::StepPostRecoveryAttempt {
                        outcome,
                        ..
                    } => Some(outcome.as_str()),
                    _ => None,
                }
                })
                .collect();
            match case {
                "not_recovered" | "absent" => {
                    if case == "not_recovered" {
                        assert_eq!(recovery_decision.status, "verified", "{case}");
                        assert_eq!(
                            recovery_decision.verdict.as_deref(),
                            Some("not_recovered"),
                            "{case}: preserve decision file verdict"
                        );
                        assert_eq!(
                            recovery_decision.detail.as_deref(),
                            Some("flake outside candidate"),
                            "{case}"
                        );
                    } else {
                        assert_eq!(recovery_decision.status, "absent", "{case}");
                        assert_eq!(
                            recovery_decision.verdict, None,
                            "{case}: preserve absent verdict"
                        );
                    }
                    assert!(
                        recovery_decision.retry_admitted,
                        "{case}: clean no-edit check repair must record retry_admitted=true"
                    );
                    assert_eq!(post_recovery_outcomes, vec!["success"], "{case}");
                    let result = outcome.expect(case);
                    assert!(result.success, "{case}: {result:?}");
                    assert_eq!(rerun_count(&host), 1, "{case}: exactly one rerun is sent");
                    assert_eq!(
                        host.status(TASK_ID),
                        TaskStatus::Done,
                        "{case}: lands without operator action"
                    );
                    assert_eq!(fx.merge_requests().len(), 1, "{case}");
                }
                "not_recovered_with_edit" => {
                    assert_eq!(recovery_decision.status, "verified", "{case}");
                    assert_eq!(
                        recovery_decision.verdict.as_deref(),
                        Some("not_recovered"),
                        "{case}"
                    );
                    assert_eq!(
                        recovery_decision.detail.as_deref(),
                        Some("partial edit left behind"),
                        "{case}"
                    );
                    assert!(
                        !recovery_decision.retry_admitted,
                        "{case}: refused no-edit check must report retry_admitted=false"
                    );
                    assert!(post_recovery_outcomes.is_empty(), "{case}");
                    match outcome {
                        Err(DispatchError::DeliveryRefused { refusal, .. }) => {
                            assert_eq!(refusal, DeliveryRefusal::RepairDispatched, "{case}");
                        }
                        other => panic!("{case}: expected RepairDispatched hold, got {other:?}"),
                    }
                    assert_eq!(
                        rerun_count(&host),
                        0,
                        "{case}: an edited worktree with not_recovered must not rerun checks"
                    );
                    assert_no_merge_or_landing(&fx, &host, TaskStatus::Review, case);
                }
                "not_recovered_ledger_refused" | "retry_ledger_refused" => {
                    let expected_verdict = if case == "retry_ledger_refused" {
                        "retry"
                    } else {
                        "not_recovered"
                    };
                    assert_eq!(recovery_decision.status, "verified", "{case}");
                    assert_eq!(
                        recovery_decision.verdict.as_deref(),
                        Some(expected_verdict),
                        "{case}"
                    );
                    assert_eq!(
                        recovery_decision.detail.as_deref(),
                        Some("flake outside candidate"),
                        "{case}"
                    );
                    assert!(
                        !recovery_decision.retry_admitted,
                        "{case}: refused ledger write must report retry_admitted=false"
                    );
                    assert!(post_recovery_outcomes.is_empty(), "{case}");
                    let error = outcome.expect_err("ledger write refusal must fail the step");
                    assert!(
                        error.to_string().contains("history write for task"),
                        "{case}: {error}"
                    );
                    assert_eq!(
                        rerun_count(&host),
                        0,
                        "{case}: refused ledger write must not rerun checks"
                    );
                    assert_no_merge_or_landing(&fx, &host, TaskStatus::Review, case);
                }
                _ => unreachable!(),
            }
        },
    );
}

#[test]
fn no_edit_check_repair_repeat_failure_holds_and_caps_rerun_at_one_per_head() {
    auto_fix_table(
        "auto_fix::no_edit_check_repair_repeat_failure_holds_and_caps_rerun_at_one_per_head",
        "not_recovered_repeat_failure",
        |case, row| {
            let (fx, host) = docs_only_pr(row);
            host.script_step_recovery_decision(orbit_engine::StepRecoveryDecisionRead::Verified {
                verdict: orbit_engine::StepRecoveryVerdict::NotRecovered,
                reason: Some("flaky integration test".into()),
                blocker: None,
            });
            host.script("test_ci_repair", json!({"mode":"no_edit_red"}));
            host.script(
                "ci.job_log",
                json!({"log":"FAIL [ 0.042s] orbit-engine::tests integration::stale_clock\n"}),
            );
            script_source_contract_repair(&fx, &host);
            let first = run_repair_job(&host, auto_fix_input(&fx));
            let first_msg = repair_dispatched_message(first, case);
            assert!(
                first_msg.contains("rerun")
                    && first_msg.contains("CI / test")
                    && first_msg.contains("integration::stale_clock"),
                "{case}: {first_msg}"
            );
            assert_eq!(
                rerun_count(&host),
                1,
                "{case}: first repeat failure stops after one rerun"
            );
            assert_candidate_head_unchanged(&fx, case);

            let second = action(&host, "pr_complete", &auto_fix_input(&fx));
            match second {
                Err(OrbitError::DeliveryRefused {
                    refusal, message, ..
                }) => {
                    assert_eq!(
                        refusal,
                        DeliveryRefusal::RepairDispatched,
                        "{case}: {message}"
                    );
                    assert!(
                        message.contains("rerun") && message.contains("CI / test"),
                        "{case}: {message}"
                    );
                }
                other => panic!("{case}: expected DeliveryRefused on repeat poll, got {other:?}"),
            }
            assert_eq!(
                rerun_count(&host),
                1,
                "{case}: rerun happens at most once per head and repair"
            );
            assert_eq!(repair_attempts(&host).len(), 1, "{case}");
            assert_candidate_head_unchanged(&fx, case);
            assert_no_merge_or_landing(&fx, &host, TaskStatus::Review, case);
        },
    );
}

/// A no-edit repair record that cannot be read may be of this head, so the
/// watcher stops, naming it, instead of admitting another repair.
#[test]
fn unreadable_no_edit_record_admits_no_repair() {
    auto_fix_table(
        "auto_fix::unreadable_no_edit_record_admits_no_repair",
        "blocked conflicting",
        |case, row| {
            let (fx, host) = docs_only_pr(row);
            host.script("test_ci_repair", json!({"mode":"no_edit_red"}));
            if case == "conflicting" {
                script_source_contract_checks(&fx, &host, "source_contract_dirty", "true");
                land_base_fix(
                    &host.repo,
                    &[("README.md", "the base rewrites the readme\n")],
                );
            } else {
                script_source_contract_repair(&fx, &host);
            }
            seed_auto_fix_history(
                &host,
                orbit_types::workflow::PR_AUTO_FIX_NO_EDIT_RERUN_EVENT,
                &json!({"pr_number": PR_NUMBER}),
            );
            let at = host.history(TASK_ID).last().unwrap().at.to_rfc3339();
            let error = super::complete_with_logical_clock(&host, &auto_fix_input(&fx))
                .expect_err(case)
                .to_string();
            assert!(
                error.contains("auto_fix_stopped")
                    && error.contains(orbit_types::workflow::PR_AUTO_FIX_NO_EDIT_RERUN_EVENT)
                    && error.contains(&at),
                "{case}: {error}"
            );
            assert!(repair_attempts(&host).is_empty(), "{case}");
            assert_eq!(rerun_count(&host), 0, "{case}");
            assert_candidate_head_unchanged(&fx, case);
            assert_no_merge_or_landing(&fx, &host, TaskStatus::Review, case);
        },
    );
}

/// Regression for ORB-26904: an independently created replacement workflow run
/// on the same head, a reservation whose rerun attempt has not appeared, and
/// legacy `SharedBudgetSpent` never claim the reserved rerun failed again or
/// send a second rerun, while the reserved run's own later failed attempt still
/// produces the `RepairDispatched` hold with its checks and tests.
#[test]
fn no_edit_distinct_run_unobserved_reservation_and_legacy_budget_never_report_rerun_failed() {
    auto_fix_table(
        "auto_fix::no_edit_distinct_run_unobserved_reservation_and_legacy_budget_never_report_rerun_failed",
        "replacement_run reserved_without_result legacy_budget_spent",
        |case, row| {
            let (fx, host) = docs_only_pr(row);
            let test_name = match case {
                "replacement_run" => "contracts::replacement_run_smoke",
                "reserved_without_result" => "contracts::no_result_smoke",
                "legacy_budget_spent" => "contracts::legacy_budget_smoke",
                _ => unreachable!(),
            };
            host.script(
                "ci.job_log",
                json!({"log": format!("test {test_name} ... FAILED\n")}),
            );
            script_source_contract_repair(&fx, &host);
            if case == "legacy_budget_spent" {
                host.script("test_ci_repair", json!({"mode":"no_edit_red"}));
                seed_attempt(
                    &host,
                    &fx.candidate,
                    PrAutoFixBlocker::FailedChecks,
                    1,
                    RUN_ID,
                );
                seed_auto_fix_history(
                    &host,
                    orbit_types::workflow::PR_AUTO_FIX_NO_EDIT_RERUN_EVENT,
                    &orbit_types::workflow::PrAutoFixNoEditRerun {
                        pr_number: PR_NUMBER.into(),
                        head_sha: fx.candidate.clone(),
                        run_id: RUN_ID.into(),
                        attempt: 1,
                    },
                );
                seed_auto_fix_history(
                    &host,
                    CI_CHECK_RERUN_EVENT,
                    &orbit_types::workflow::CiCheckRerunRecord {
                        head: Some(fx.candidate.clone()),
                        pr_number: Some(42),
                        run_id: Some(12_345),
                        event: Some(orbit_types::workflow::CiCheckRerunEvent::PullRequest),
                        jobs: Vec::new(),
                        legacy_pull_requests: Vec::new(),
                    },
                );
                let error = super::complete_with_logical_clock(&host, &auto_fix_input(&fx))
                    .expect_err("legacy spent budget holds without a second send");
                assert!(
                    matches!(
                        error,
                        OrbitError::DeliveryRefused {
                            refusal: DeliveryRefusal::RepairDispatched,
                            ..
                        }
                    ),
                    "{case}: legacy budget exhaustion holds as RepairDispatched: {error}"
                );
                let message = error.to_string();
                assert!(
                    message.contains("the no-edit repair rerun is spent"),
                    "{case}: {message}"
                );
                assert!(
                    !message.contains("its one rerun")
                        && !message.contains("failed again")
                        && !message.contains(test_name),
                    "{case}: must not falsely report rerun failure: {message}"
                );
                assert_eq!(
                    rerun_count(&host),
                    1,
                    "{case}: legacy budget prevents any rerun send"
                );
                assert_eq!(repair_attempts(&host).len(), 1, "{case}");
                assert_candidate_head_unchanged(&fx, case);
                assert_no_merge_or_landing(&fx, &host, TaskStatus::Review, case);
                return;
            }

            let repair_mode = if case == "replacement_run" {
                "no_edit_replacement_run"
            } else {
                "no_edit_reserved_no_result"
            };
            host.script("test_ci_repair", json!({"mode": repair_mode}));
            let outcome =
                super::with_completion_clock(|| run_repair_job(&host, auto_fix_input(&fx)));
            let message = repair_dispatched_message(outcome, case);
            let stop_message = message
                .split("; original error before recovery:")
                .next()
                .unwrap();
            assert!(
                stop_message.contains("already admitted")
                    && !stop_message.contains("its one rerun")
                    && !stop_message.contains("failed again")
                    && !stop_message.contains(test_name),
                "{case}: must not falsely attribute unobserved/distinct run failure to the reserved rerun: {message}"
            );
            let history = host.history(TASK_ID);
            assert!(
                history
                    .iter()
                    .any(|entry| entry.event == "pr_auto_fix_ci_rerun_hold"),
                "{case}: planner waits and observes instead of claiming rerun failure"
            );
            assert_eq!(
                rerun_count(&host),
                1,
                "{case}: existing budget prevents a second send"
            );
            assert_eq!(
                history
                    .iter()
                    .filter(|entry| entry.event == orbit_types::workflow::CI_RERUN_RESERVED_EVENT)
                    .count(),
                1,
                "{case}: exactly one rerun reservation is created"
            );
            assert_eq!(repair_attempts(&host).len(), 1, "{case}");
            assert_candidate_head_unchanged(&fx, case);
            assert_no_merge_or_landing(&fx, &host, TaskStatus::Review, case);

            if case == "replacement_run" {
                fs::remove_file(fx.forge.join("rerun-run-id")).unwrap();
                fs::write(fx.forge.join("rerun-attempt"), "2\n").unwrap();
                host.script(
                    "ci.job_log",
                    json!({"log": "test contracts::same_run_retry ... FAILED\n"}),
                );
                let later = super::complete_with_logical_clock(&host, &auto_fix_input(&fx));
                let later_msg = match later {
                    Err(OrbitError::DeliveryRefused {
                        refusal, message, ..
                    }) => {
                        assert_eq!(
                            refusal,
                            DeliveryRefusal::RepairDispatched,
                            "{case}: {message}"
                        );
                        message
                    }
                    other => panic!(
                        "{case}: expected RepairDispatched hold on same-run later attempt, got {other:?}"
                    ),
                };
                assert!(
                    later_msg.contains("its one rerun")
                        && later_msg.contains("failed again")
                        && later_msg.contains("CI / test")
                        && later_msg.contains("contracts::same_run_retry"),
                    "{case}: same-run later failed attempt still reports checks and tests: {later_msg}"
                );
                assert_eq!(rerun_count(&host), 1, "{case}: still only one rerun sent");
            }
        },
    );
}

// An admitted CI repair is published through the real PR executor first.
// Completion then receives its original H0 checkpoint after the base advances.
#[test]
fn published_ci_repair_conflict_refresh_keeps_authenticated_head_and_guards() {
    auto_fix_table(
        "auto_fix::published_ci_repair_conflict_refresh_keeps_authenticated_head_and_guards",
        "refresh reviewed review_required real_conflict ordinary_stale budget validation_failed remote_moved remote_deleted wrong_base",
        |case, row| {
            tracing::info!(case, "published CI repair conflict");
            let (fx, host) = auto_fix_resume_fixture(row);
            fs::write(fx.repo.join("repair.txt"), "CI repair\n").unwrap();
            git(&fx.repo, &["add", "repair.txt"]);
            git(&fx.repo, &["commit", "-m", "admitted CI repair"]);
            let repaired = fx.head();
            host.require_commands(&["test -f repair.txt"]);
            let mut input = auto_fix_input(&fx);
            let published = action(&host, "pr_complete", &input).unwrap();
            assert_eq!(published["merge"]["head_sha"], repaired);
            assert_eq!(fx.remote_tip(BRANCH), repaired);
            let pushes = repair_pushes(&host);
            assert_eq!(pushes.len(), 1);
            assert_eq!(pushes[0].from_head_sha, fx.candidate);
            assert_eq!(pushes[0].to_head_sha, repaired);
            let failed_history = host.history(TASK_ID);

            if case == "real_conflict" {
                fx.commit_on_base(FEATURE, "base conflicts with candidate\n");
            } else {
                fx.advance_base();
            }
            let base = fx.remote_tip(BASE);
            let mut checks = vec!["success"; fx.status_reads()];
            checks.extend(["dirty", "success"]);
            fx.script_checks(&checks);
            if matches!(case, "reviewed" | "review_required") {
                input["reviewed_head_sha"] = json!(repaired);
                input["re_review_on_conflict"] = json!(case == "reviewed");
            } else if case == "ordinary_stale" {
                input["auto_fix"] = json!(false);
            } else if case == "budget" {
                seed_spent(&host, 2, PrAutoFixBlocker::Conflict, "sibling-run");
            } else if case == "validation_failed" {
                host.require_commands(&["exit 23"]);
            } else if case == "remote_moved" {
                // Validation is the deterministic rendezvous: another
                // writer moves the remote after rebase's ownership read.
                host.require_commands(&[&format!("repair_race_sha=$(git -c user.name=Other -c user.email=other@example.invalid commit-tree HEAD^{{tree}} -p {repaired} -m foreign) && git push origin \"$repair_race_sha:refs/heads/{BRANCH}\"")]);
            } else if case == "remote_deleted" {
                host.require_commands(&[&format!("git push origin :refs/heads/{BRANCH}")]);
            } else if case == "wrong_base" {
                fs::write(fx.forge.join("pr-base"), "main\n").unwrap();
            }
            let result = action(&host, "pr_complete", &input);
            match case {
                "refresh" => {
                    let output = result.expect("authenticated H1 must refresh automatically despite the original H0 checkpoint");
                    let refreshed = fx.head();
                    assert_ne!(refreshed, repaired);
                    assert_eq!(git(&fx.repo, &["show", "HEAD:repair.txt"]), "CI repair");
                    assert_green_repair_published(&fx, &host, &output["merge"], &refreshed, case);
                    let pushes = repair_pushes(&host);
                    assert_eq!(pushes.len(), 2);
                    assert_eq!(pushes[1].from_head_sha, repaired);
                    assert_eq!(pushes[1].to_head_sha, refreshed);
                    assert_eq!(pushes[1].blocker, PrAutoFixBlocker::Conflict);
                }
                "reviewed" => {
                    let output = result
                        .expect("reviewed authenticated H1 must rebase for independent re-review");
                    assert_eq!(output["re_review_required"], true);
                    assert_eq!(output["rebased"]["head_sha_before"], repaired);
                    assert_eq!(output["rebased"]["remote_sha_before"], repaired);
                    assert_eq!(output["rebased"]["head_sha"], fx.head());
                    assert_ne!(fx.head(), repaired);
                    assert_validated_head(&host, &fx.head(), case);
                    assert_eq!(
                        fx.remote_tip(BRANCH),
                        repaired,
                        "re-review precedes publication"
                    );
                }
                "real_conflict" => {
                    let conflict = completion_conflict(result);
                    assert_eq!(conflict.target_base_sha, base);
                    assert_eq!(
                        fx.remote_tip(BRANCH),
                        repaired,
                        "conflict recovery retains the owned H1 lease"
                    );
                    assert_eq!(conflict.conflicting_paths, vec![FEATURE.to_string()]);
                    // [ORB-35410] The review-only watcher spent its conflict
                    // attempt on exactly the head the stopped rebase holds:
                    // the record the conflict-recovery leaf's admission
                    // requires in place of `completion: done`.
                    let attempt = repair_attempts(&host).pop().unwrap();
                    assert_eq!(attempt.blocker, PrAutoFixBlocker::Conflict);
                    assert_eq!(attempt.head_sha, repaired);
                    assert_eq!(attempt.run_id, RUN_ID);
                    assert_eq!(input["completion"], "review");
                    let recovered_fx = Fixture {
                        candidate: repaired.clone(),
                        ..fx
                    };
                    let recovered =
                        recover_completion(&recovered_fx, &host, &conflict, "resolved\n");
                    let mut checks = vec!["success"; recovered_fx.status_reads()];
                    checks.extend(["dirty", "success"]);
                    recovered_fx.script_checks(&checks);
                    let output = action(&host, "pr_complete", &input).expect(
                        "certified conflict recovery refreshes the same authenticated head",
                    );
                    assert_green_repair_published(
                        &recovered_fx,
                        &host,
                        &output["merge"],
                        &recovered,
                        case,
                    );
                    assert!(recovered_fx.merge_requests().is_empty());
                    assert_eq!(recovered_fx.remote_tip(BASE), base);
                    assert_eq!(host.status(TASK_ID), TaskStatus::Review);
                    assert_eq!(input["published_head_sha"], pushes[0].from_head_sha);
                    assert_eq!(repair_attempts(&host).len(), 2);
                    assert!(host.history(TASK_ID).starts_with(&failed_history));
                    let pushes = repair_pushes(&host);
                    assert_eq!(pushes.last().unwrap().from_head_sha, repaired);
                    assert_eq!(pushes.last().unwrap().to_head_sha, recovered);
                    return;
                }
                _ => {
                    let error = result.expect_err(case).to_string();
                    let expected = match case {
                        "budget" => "auto_fix_budget_exhausted",
                        "review_required" => "review_gate_stale",
                        "validation_failed" => "23",
                        "remote_moved" | "remote_deleted" => "push_lease_lost",
                        _ => "delivery_evidence_stale",
                    };
                    assert!(error.contains(expected), "{case}: {error}");
                    if case == "remote_moved" {
                        assert_ne!(
                            fx.remote_tip(BRANCH),
                            fx.head(),
                            "concurrent publication survives"
                        );
                        assert_ne!(fx.remote_tip(BRANCH), repaired);
                    } else if case == "remote_deleted" {
                        assert!(
                            git(
                                &fx.repo,
                                &["ls-remote", "origin", &format!("refs/heads/{BRANCH}")]
                            )
                            .is_empty(),
                            "deleted branch is never recreated"
                        );
                    } else {
                        assert_eq!(fx.remote_tip(BRANCH), repaired, "refusal leaves H1 intact");
                    }
                }
            }
            assert_eq!(
                repair_attempts(&host).len(),
                match case {
                    "budget" => 3,
                    "ordinary_stale" | "wrong_base" | "review_required" => 1,
                    _ => 2,
                },
                "cumulative admission budget: {case}"
            );
            assert_eq!(
                input["published_head_sha"], fx.candidate,
                "original provenance remains immutable"
            );
            assert!(
                host.history(TASK_ID).starts_with(&failed_history),
                "failed/admitted history is retained"
            );
            assert_no_merge_or_landing(&fx, &host, TaskStatus::Review, case);
            assert_eq!(fx.remote_tip(BASE), base, "repair does not modify the base");
        },
    );
}

#[test]
fn auto_fix_anchors_emitted_failure_after_printed_commands_and_before_cleanup() {
    auto_fix_table(
        "auto_fix::auto_fix_anchors_emitted_failure_after_printed_commands_and_before_cleanup",
        "raw raw_timestamp_tabs raw_timestamp_tabbed_error raw_timestamp_tabbed_compiler columns successful_step unclosed orphan truncated incomplete selected wrong_step",
        |case, row| {
            let actual =
                "step.sh: line 8: scripts/ci/ci-download-verified.sh: No such file or directory";
            let signature =
                "step.sh: line <n>: scripts/ci/ci-download-verified.sh: no such file or directory";
            let display = "##[group]Run preflight\n  emit \"::error title=insufficient runner disk::need more space\"\n  error[E0123]: printed compiler text\n  lost communication with the server\n##[endgroup]\n";
            let (fx, host) = opened_review(row);
            host.script(
                "ci.commit_jobs",
                json!({"jobs":[{
                    "name":"test", "workflow":"CI", "conclusion":"failure",
                    "run_id":10, "job_id":11, "failed_step":"Install cargo-nextest"
                }]}),
            );
            let (diagnostic, expected) = match case {
                "raw_timestamp_tabbed_error" => {
                    ("error:\tactual\tinvariant", "error: actual invariant")
                }
                "raw_timestamp_tabbed_compiler" => (
                    "error[E0433]:\tcannot find module\t`real`",
                    "error[e0433]: cannot find module `real`",
                ),
                _ => (actual, signature),
            };
            let mut log = format!(
                "{display}preflight passed\n{display}{diagnostic}\n##[error]Process completed with exit code 127.\n{}",
                "post-job cleanup completed\n".repeat(1000)
            );
            let raw_timestamp = case.starts_with("raw_timestamp_");
            if raw_timestamp {
                let timestamp = "2026-10-15T02:42:56Z";
                log = format!(
                    "{timestamp} ##[group]Run preflight\n{timestamp}   printf 'key\tvalue\tdetail\\n'\n{timestamp}   key\tvalue\t##[endgroup]\n{timestamp}   error[E0123]: printed compiler text\n{timestamp} ##[endgroup]\n{timestamp} {diagnostic}\n{timestamp} ##[error]Process completed with exit code 127."
                );
            }
            if matches!(case, "columns" | "successful_step" | "wrong_step") {
                let step = if case == "wrong_step" {
                    "successful setup"
                } else {
                    "Install cargo-nextest"
                };
                log = log
                    .lines()
                    .enumerate()
                    .map(|(index, line)| {
                        let step =
                            if case == "successful_step" && index < display.lines().count() + 1 {
                                "successful setup"
                            } else {
                                step
                            };
                        format!("test\t{step}\t2026-10-15T02:42:56Z \x1b[31m{line}\x1b[0m\n")
                    })
                    .collect();
            } else if case == "unclosed" {
                log = "##[group]Run verify\n  ##[error]printed failure\n".into();
            } else if case == "orphan" {
                log = "  ##[error]printed failure\n##[endgroup]\n##[error]Process completed with exit code 127.\n".into();
            }
            let source = if raw_timestamp {
                orbit_tools::github_cli::SOURCE_JOB_API_LOG
            } else {
                orbit_tools::github_cli::SOURCE_RUN_LOG
            };
            let mut response = json!({"log":log, "truncated":false,
                "source_complete":true, "source":source});
            if matches!(case, "truncated" | "selected" | "wrong_step") {
                response["truncated"] = json!(true);
            }
            if case == "selected" {
                response["log"] = json!("cleanup only");
                response["diagnostic"] = json!(format!(
                    "{display}{actual}\n##[error]Process completed with exit code 127."
                ));
            } else if case == "wrong_step" || raw_timestamp {
                response["diagnostic"] = response["log"].clone();
            } else if case == "incomplete" {
                response["source_complete"] = json!(false);
            }
            host.script("ci.job_log", response);
            let error = failed_check_message(&fx, &host, case);
            let actionable = !matches!(
                case,
                "unclosed" | "orphan" | "truncated" | "incomplete" | "wrong_step"
            );
            assert_eq!(is_check_repair(&error), actionable, "{case}: {error}");
            if actionable {
                assert!(
                    error.contains(&format!("with signature `{expected}`")),
                    "{case}: {error}"
                );
                assert!(
                    error.contains(diagnostic),
                    "{case}: repair evidence must retain the emitted failure: {error}"
                );
            } else {
                assert!(
                    error.contains("no emitted diagnostic") || error.contains("could not be read"),
                    "{case}: {error}"
                );
                assert!(repair_attempts(&host).is_empty());
            }
            assert!(error.len() < 12000, "repair evidence remains bounded");
            assert_no_merge_or_landing(&fx, &host, TaskStatus::Review, case);
        },
    );
}

/// Oversized evidence must reach public repair admission without granting
/// authority to partial, ambiguous or differently attributed regions.
#[test]
fn auto_fix_preserves_complete_oversized_failure_regions() {
    auto_fix_table(
        "auto_fix::auto_fix_preserves_complete_oversized_failure_regions",
        "columns unattributed raw runner_regions source_incomplete source_missing command_incomplete selection_incomplete selection_missing source_unknown provenance_missing step_missing multiple_steps job_conflict step_conflict mixed_labels omitted_conflict ambiguous_raw tail_only",
        |case, row| {
            writeln!(std::io::stderr(), "oversized-failure-region-case: {case}").unwrap();
            let (fx, host) = opened_review(row);
            let label = if case == "unattributed" {
                "UNKNOWN STEP"
            } else {
                "Tests"
            };
            let columns = format!("test\t{label}\t");
            let prefix = if matches!(case, "raw" | "ambiguous_raw") {
                ""
            } else {
                &columns
            };
            let padding = format!("{prefix}PASS [ 0.001s] suite passing_test\n").repeat(6000);
            let failure = if case == "runner_regions" {
                "error[E0433]: cannot find module `real_failure`"
            } else {
                "FAIL [ 0.123s] suite real_failure"
            };
            let mut raw = format!(
                "{prefix}##[group]Run cargo nextest run\n{prefix}##[endgroup]\n{padding}{prefix}{failure}\n{prefix}thread 'real_failure' panicked at tests/sample.rs:12:3:\n{prefix}assertion failed: operation completed\n{padding}{prefix}##[error]Process completed with exit code 100.\n"
            );
            if case == "omitted_conflict" {
                raw = raw.replacen("test\tTests\tPASS", "test\tOther\tPASS", 1);
            } else if case == "ambiguous_raw" {
                raw.insert_str(0, "##[group]Run earlier\n##[endgroup]\n##[error]Process completed with exit code 1.\n");
            }
            assert!(
                raw.len() > 262_144,
                "exercise the full-command retention cap"
            );
            let mut collector = orbit_tools::github_cli::StreamedLogCollector::new(65_536, 40);
            collector.push(raw.as_bytes());
            let log = collector.finish();
            assert!(log.source_complete && log.truncated && log.diagnostic.is_none());
            let regions = log.failure_regions.unwrap();
            assert!(regions["text"].as_str().unwrap().len() <= 65_536);
            assert_eq!(
                regions["command_complete"],
                !matches!(case, "omitted_conflict" | "ambiguous_raw")
            );
            let source = if prefix.is_empty() {
                "job_api_log"
            } else {
                "run_log"
            };
            let mut response = json!({"log":log.text, "truncated":true,
                "source_complete":true, "source":source, "failure_regions":regions});
            let mut job = json!({"name":"test", "workflow":"CI", "conclusion":"failure",
                "run_id":10, "job_id":11, "failed_step":"Tests", "failed_steps":["Tests"]});
            match case {
                "source_incomplete" => response["source_complete"] = json!(false),
                "source_missing" => {
                    response.as_object_mut().unwrap().remove("source_complete");
                }
                "command_incomplete" => {
                    response["failure_regions"]["command_complete"] = json!(false)
                }
                "selection_incomplete" => {
                    response["failure_regions"]["selection_complete"] = json!(false)
                }
                "selection_missing" => {
                    response["failure_regions"]
                        .as_object_mut()
                        .unwrap()
                        .remove("selection_complete");
                }
                "source_unknown" => response["source"] = json!("unknown"),
                "provenance_missing" => {
                    response.as_object_mut().unwrap().remove("source");
                }
                "step_missing" => {
                    job.as_object_mut().unwrap().remove("failed_steps");
                }
                "multiple_steps" => job["failed_steps"] = json!(["Tests", "Other"]),
                "job_conflict" => {
                    let text = response["failure_regions"]["text"].as_str().unwrap();
                    response["failure_regions"]["text"] = json!(text.replace("test\t", "other\t"));
                }
                "step_conflict" | "mixed_labels" => {
                    let text = response["failure_regions"]["text"].as_str().unwrap();
                    response["failure_regions"]["text"] = json!(text.replacen(
                        "test\tTests\t",
                        if case == "step_conflict" {
                            "test\tOther\t"
                        } else {
                            "test\tUNKNOWN STEP\t"
                        },
                        1
                    ));
                }
                "tail_only" => {
                    response.as_object_mut().unwrap().remove("failure_regions");
                }
                _ => {}
            }
            // Exercise the real private adapter and streaming read as
            // part of public completion, not just a scripted projection.
            if matches!(
                case,
                "columns" | "unattributed" | "runner_regions" | "multiple_steps"
            ) {
                fs::write(fx.forge.join("failed-command-log"), raw).unwrap();
                let mut steps = vec![json!({"name":"Tests", "conclusion":"failure"})];
                if case == "multiple_steps" {
                    steps.push(json!({"name":"Other", "conclusion":"failure"}));
                }
                fs::write(
                    fx.forge.join("failed-command-jobs"),
                    serde_json::to_vec(&json!({"jobs":[{
                        "id":11, "name":"test", "conclusion":"failure", "steps":steps
                    }]}))
                    .unwrap(),
                )
                .unwrap();
            } else {
                host.script("ci.job_log", response);
                host.script("ci.commit_jobs", json!({"jobs":[job]}));
            }
            let error = failed_check_message(&fx, &host, case);
            let actionable = matches!(case, "columns" | "unattributed" | "raw" | "runner_regions");
            assert_eq!(is_check_repair(&error), actionable, "{case}: {error}");
            assert_eq!(
                repair_attempts(&host).len(),
                usize::from(actionable),
                "{case}: invalid evidence spends no repair authority"
            );
            if actionable {
                let signature = if case == "runner_regions" {
                    "error[e0433]: cannot find module `real_failure`"
                } else {
                    "fail [ <n>.<n>s] suite real_failure"
                };
                assert!(
                    error.contains(&format!("with signature `{signature}`")),
                    "{case}: stable failure identity: {error}"
                );
                assert!(
                    error.contains(failure),
                    "{case}: preserve the middle failure: {error}"
                );
                assert!(
                    error.contains("assertion failed: operation completed"),
                    "{case}: preserve captured output: {error}"
                );
            } else {
                assert!(error.contains("could not be read"), "{case}: {error}");
            }
            assert!(error.len() < 12000, "repair evidence stays bounded");
            assert!(!fx.forge_calls().iter().any(|call| call == "run rerun"));
            assert_eq!(fx.head(), fx.candidate);
            assert_nothing_landed(&fx, &host, TaskStatus::Review, case);
            test_env::record_scenario_pass(&format!("oversized_failure_regions/{case}"));
        },
    );
}

/// An unrelated optional failure must not end the authenticated required wait.
#[test]
fn auto_fix_watches_required_running_beside_optional_failure() {
    isolated(
        "auto_fix::auto_fix_watches_required_running_beside_optional_failure",
        |sandbox| {
            let (fx, host) = opened_review(sandbox);
            host.script("ci.prerequisite_evidence", json!({"evidence":null}));
            fx.script_checks(&["mixed_pending", "mixed_pending", "mixed_success"]);
            let input = waited_auto_fix_input(&fx, 15, None);
            let clock = std::rc::Rc::new(std::cell::Cell::new(1_000_u64));
            let reads = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
            let now = clock.clone();
            let elapsed = clock.clone();
            let captured = reads.clone();
            let completed = orbit_engine::test_support::with_prerequisite_clock(
                move || now.get(),
                move |label, timeout| captured.borrow_mut().push((label.to_string(), timeout)),
                || {
                    orbit_engine::test_support::with_vcs_retry_wait(
                        move |duration| elapsed.set(elapsed.get() + duration.as_millis() as u64),
                        || action(&host, "pr_complete", &input),
                    )
                },
            )
            .expect("optional failure must not stop the current required running watcher");
            assert_eq!(
                *reads.borrow(),
                [
                    ("PR status".into(), 15_000),
                    ("PR required checks".into(), 15_000),
                    // Check-wait polls verify current PR state before reading check runs.
                    // Concluded checks fall through to the full gate read.
                    ("PR check-wait identity".into(), 10_000),
                    ("commit check runs".into(), 10_000),
                    ("PR check-wait identity".into(), 5_000),
                    ("commit check runs".into(), 5_000),
                    ("PR status".into(), 5_000),
                    ("PR required checks".into(), 5_000),
                    // A mergeable head reads rules and classic protection before
                    // it accepts the forge's answer.
                    ("PR branch rules".into(), 5_000),
                    ("PR branch protection".into(), 5_000)
                ],
                "all observations consume the original absolute completion deadline"
            );
            assert_eq!(completed["merge"]["reason"], "auto_fix_mergeable");
            assert_eq!(completed["merge"]["head_sha"], fx.candidate);
            assert_eq!(completed["merge"]["waited_seconds"], 10);
            assert_eq!(fx.status_reads(), 3, "watch until required success");
            assert!(repair_attempts(&host).is_empty());
            assert_eq!(fx.head(), fx.candidate, "no source repair");
            assert_eq!(fx.remote_tip(BRANCH), fx.candidate);
            assert_nothing_landed(&fx, &host, TaskStatus::Review, "required running");
            assert!(!fx.forge_calls().iter().any(|call| call == "run rerun"));
        },
    );
}

#[test]
fn auto_fix_mixed_failure_wait_preserves_recovery_and_refusals() {
    auto_fix_table(
        "auto_fix::auto_fix_mixed_failure_wait_preserves_recovery_and_refusals",
        "required_failure optional_pending administrative review foreign_head foreign_commit missing_head unknown_required unclassified truncated malformed auth timeout changed_head changed_base",
        |case, row| {
            let (fx, host) = opened_review(row);
            host.script("ci.prerequisite_evidence", json!({"evidence":null}));
            fx.script_checks(&["mixed_pending", "mixed_success"]);
            let mut input = auto_fix_input(&fx);
            let mut policy = json!({"headRefOid":fx.candidate,"commits":{"nodes":[{"commit":{
                "oid":fx.candidate,"statusCheckRollup":{"contexts":{
                    "pageInfo":{"hasNextPage":false},"nodes":[
                        {"name":"test","isRequired":true,"status":"IN_PROGRESS","conclusion":""},
                        {"name":"coverage","isRequired":false,"status":"COMPLETED","conclusion":"FAILURE"}
                    ]}
                }
            }}]}});
            let mut expected = match case {
                "optional_pending" | "administrative" => "only optional checks failed",
                "review" => "review is required (REVIEW_REQUIRED)",
                "foreign_head" | "foreign_commit" | "missing_head" => "current head",
                "unknown_required" => "unreadable",
                "unclassified" => "did not say whether",
                "truncated" => "truncated",
                "malformed" => "no pull request",
                "auth" => "HTTP 401",
                _ => "auto_fix_stopped",
            };
            match case {
                "required_failure" => {
                    fx.script_checks(&["mixed_failure"]);
                    let nodes = &mut policy["commits"]["nodes"][0]["commit"]["statusCheckRollup"]["contexts"]
                        ["nodes"];
                    nodes[0]["status"] = json!("COMPLETED");
                    nodes[0]["conclusion"] = json!("FAILURE");

                    host.script("ci.commit_jobs", json!({"jobs":[{"name":"test","conclusion":"failure","run_id":10,"job_id":11,"failed_step":"compile"}]}));
                    host.script(
                        "ci.job_log",
                        json!({"log":"error[E0433]: cannot find module `broken`"}),
                    );
                }
                "optional_pending" => {
                    policy["commits"]["nodes"][0]["commit"]["statusCheckRollup"]["contexts"]["nodes"]
                        [0]["isRequired"] = json!(false)
                }
                "administrative" => {
                    let check = &mut policy["commits"]["nodes"][0]["commit"]["statusCheckRollup"]["contexts"]
                        ["nodes"][0];
                    check["status"] = json!("COMPLETED");
                    check["conclusion"] = json!("SUCCESS");
                }
                "review" => fs::write(fx.forge.join("review-decision"), "REVIEW_REQUIRED").unwrap(),
                "foreign_head" => policy["headRefOid"] = json!("foreign"),
                "foreign_commit" => {
                    policy["commits"]["nodes"][0]["commit"]["oid"] = json!("foreign")
                }
                "missing_head" => {
                    policy.as_object_mut().unwrap().remove("headRefOid");
                }
                "unknown_required" => {
                    policy["commits"]["nodes"][0]["commit"]["statusCheckRollup"]["contexts"]["nodes"]
                        [0]["status"] = json!("UNKNOWN_STATE")
                }
                "unclassified" => {
                    policy["commits"]["nodes"][0]["commit"]["statusCheckRollup"]["contexts"]["nodes"][0].as_object_mut().unwrap().remove("isRequired");
                }
                "truncated" => {
                    policy["commits"]["nodes"][0]["commit"]["statusCheckRollup"]["contexts"]["pageInfo"]
                        ["hasNextPage"] = json!(true)
                }
                "malformed" => policy = Value::Null,
                "auth" => fs::write(fx.forge.join("required-auth"), "").unwrap(),
                "timeout" => {
                    fx.script_checks(&["mixed_pending"]);
                    input["max_wait_seconds"] = json!(10);
                    expected = "timed out after 10s";
                }
                "changed_head" => {
                    fs::write(fx.forge.join("pr-head"), "other-branch").unwrap();
                    expected = "delivery_evidence_stale";
                }
                "changed_base" => {
                    fs::write(fx.forge.join("pr-base"), "main").unwrap();
                    expected = "delivery_evidence_stale";
                }
                _ => unreachable!(),
            }
            fs::write(
                fx.forge.join("required-policy"),
                serde_json::to_vec(&json!({"data":{"repository":{"pullRequest":policy}}})).unwrap(),
            )
            .unwrap();
            let error = action(&host, "pr_complete", &input)
                .expect_err(case)
                .to_string();
            if case == "required_failure" {
                assert!(
                    is_check_repair(&error),
                    "eligible required failure: {error}"
                );
            } else {
                assert!(error.contains(expected), "{case}: {error}");
            }
            assert_eq!(
                repair_attempts(&host).len(),
                usize::from(case == "required_failure"),
                "{case}: only required failure admits recovery"
            );
            assert_eq!(
                fx.status_reads(),
                if case == "timeout" { 2 } else { 1 },
                "{case}: no broad pending-first wait"
            );
            assert!(fx.merge_requests().is_empty(), "{case}: no merge authority");
            assert!(
                !fx.forge_calls().iter().any(|call| call == "run rerun"),
                "{case}: no infrastructure rerun"
            );
            assert_candidate_head_unchanged(&fx, case);
            assert_nothing_landed(&fx, &host, TaskStatus::Review, case);
        },
    );
}

/// Mixed optional check failure alongside a skipped/neutral required check
/// must name the unpassed required check and auto_fix route separately from
/// the optional failure, without blaming the optional failure or changing
/// gate or settlement proof policy.
#[test]
fn auto_fix_reports_skipped_required_check_separately_from_optional_failure() {
    auto_fix_table(
        "auto_fix::auto_fix_reports_skipped_required_check_separately_from_optional_failure",
        "skipped_never_failed skipped_absent_history neutral_prior_failure",
        |case, row| {
            let (fx, host) = opened_review(row);
            host.script("ci.prerequisite_evidence", json!({"evidence": null}));
            fx.script_checks(&["mixed_pending"]);
            let conclusion = if case == "neutral_prior_failure" {
                "NEUTRAL"
            } else {
                "SKIPPED"
            };
            let suite = json!({
                "app": {"databaseId": 1},
                "workflowRun": {"workflow": {"name": "CI", "databaseId": 7}}
            });
            let mut commit = json!({
                "oid": fx.candidate,
                "statusCheckRollup": {"contexts": {
                    "pageInfo": {"hasNextPage": false},
                    "nodes": [
                        {
                            "name": "ci (ubuntu-latest)",
                            "isRequired": true,
                            "status": "COMPLETED",
                            "conclusion": "SUCCESS",
                            "checkSuite": suite
                        },
                        {
                            "name": "ci (macos-latest)",
                            "isRequired": true,
                            "status": "COMPLETED",
                            "conclusion": conclusion,
                            "checkSuite": suite
                        },
                        {
                            "name": "coverage",
                            "isRequired": false,
                            "status": "COMPLETED",
                            "conclusion": "FAILURE"
                        }
                    ]
                }}
            });
            if case != "skipped_absent_history" {
                let failed_nodes = if case == "neutral_prior_failure" {
                    json!([{"name": "ci (macos-latest)"}])
                } else {
                    json!([])
                };
                commit["checkSuites"] = json!({
                    "pageInfo": {"hasNextPage": false},
                    "nodes": [{
                        "app": {"databaseId": 1},
                        "workflowRun": {"workflow": {"name": "CI", "databaseId": 7}},
                        "checkRuns": {
                            "pageInfo": {"hasNextPage": false},
                            "nodes": failed_nodes
                        }
                    }]
                });
            }
            let policy = json!({
                "headRefOid": fx.candidate,
                "baseRefName": BASE,
                "commits": {"nodes": [{"commit": commit}]}
            });
            fs::write(
                fx.forge.join("required-policy"),
                serde_json::to_vec(&json!({"data": {"repository": {"pullRequest": policy}}}))
                    .unwrap(),
            )
            .unwrap();
            let error = action(&host, "pr_complete", &auto_fix_input(&fx)).expect_err(case);
            assert_refusal(&error, DeliveryRefusal::CheckEvidenceInconclusive, case);
            let message = error.to_string();
            assert!(
                !message.contains("only optional checks failed"),
                "{case}: must not blame optional failure: {message}"
            );
            assert!(
                message.contains("auto_fix check-repair route"),
                "{case}: must name route: {message}"
            );
            assert!(
                message.contains("CI / ci (macos-latest)"),
                "{case}: must name unpassed required check: {message}"
            );
            assert!(
                message.contains(&conclusion.to_ascii_lowercase()),
                "{case}: must name conclusion: {message}"
            );
            let expected_proof = if case == "skipped_never_failed" {
                "accepted by branch protection with no prior failure on this head, no explicit passing run"
            } else {
                "no passing run on this head; prior failure or incomplete check history"
            };
            assert!(
                message.contains(expected_proof),
                "{case}: must report proof status: {message}"
            );
            assert!(
                message.contains("optional check failure(s) (coverage) did not cause this refusal"),
                "{case}: must separate optional failure as non-causal: {message}"
            );
            assert!(repair_attempts(&host).is_empty(), "{case}");
            assert!(fx.merge_requests().is_empty(), "{case}");
            assert_candidate_head_unchanged(&fx, case);
            assert_nothing_landed(&fx, &host, TaskStatus::Review, case);
        },
    );
}

/// An external merge observed while waiting for checks must still be refused
/// when a required check is skipped without complete passing/never-failed
/// history, even when the only failed check is optional.
#[test]
fn external_merge_refuses_skipped_required_check_without_passing_proof() {
    isolated(
        "auto_fix::external_merge_refuses_skipped_required_check_without_passing_proof",
        |row| {
            let (fx, host) = opened_review(row);
            host.script("ci.prerequisite_evidence", json!({"evidence": null}));
            fx.script_checks(&["merge_pending"]);
            let policy = json!({
                "headRefOid": fx.candidate,
                "baseRefName": BASE,
                "commits": {"nodes": [{"commit": {
                    "oid": fx.candidate,
                    "statusCheckRollup": {"contexts": {
                        "pageInfo": {"hasNextPage": false},
                        "nodes": [
                            {
                                "name": "ci (ubuntu-latest)",
                                "isRequired": true,
                                "status": "COMPLETED",
                                "conclusion": "SUCCESS"
                            },
                            {
                                "name": "ci (macos-latest)",
                                "isRequired": true,
                                "status": "COMPLETED",
                                "conclusion": "SKIPPED"
                            },
                            {
                                "name": "coverage",
                                "isRequired": false,
                                "status": "COMPLETED",
                                "conclusion": "FAILURE"
                            }
                        ]
                    }}
                }}]}
            });
            fs::write(
                fx.forge.join("required-policy"),
                serde_json::to_vec(&json!({"data": {"repository": {"pullRequest": policy}}}))
                    .unwrap(),
            )
            .unwrap();
            let forge = fx.forge.clone();
            let candidate = fx.candidate.clone();
            let mut input = fx.complete_ungated_input();
            input["max_wait_seconds"] = json!(15);
            input["poll_interval_seconds"] = json!(5);
            let error = orbit_engine::test_support::with_vcs_retry_wait(
                move |_| {
                    fs::write(forge.join("merged"), &candidate).unwrap();
                },
                || action(&host, "pr_complete", &input),
            )
            .expect_err("external merge without macOS passing proof must be refused");
            assert_refusal(
                &error,
                DeliveryRefusal::RequirementsUnsatisfied,
                "external merge without passing proof",
            );
            let message = error.to_string();
            assert!(
                message.contains("merged without passing check evidence"),
                "{message}"
            );
            assert!(
                !message.contains("coverage"),
                "must not imply optional failure caused settlement refusal: {message}"
            );
            assert!(fx.merge_requests().is_empty());
            assert_eq!(host.status(TASK_ID), TaskStatus::Review);
        },
    );
}

/// [ORB-16185] A required provider-app aggregate fails on the exact head
/// with source annotations while its analysis job passes and no workflow job
/// answers it. Its authenticated annotations admit the one same-PR repair,
/// retained before admission, which is validated, published and watched to a
/// green head; the mixed row proves the aggregate is not hidden by a failed
/// workflow job beside it. Annotations that are foreign, stale, unbound to
/// the policy read's identity, non-source or outside the checkout refuse the
/// repair and leave the candidate and its budget untouched.
#[test]
fn auto_fix_repairs_required_aggregate_from_authenticated_source_annotations() {
    auto_fix_table(
        "auto_fix::auto_fix_repairs_required_aggregate_from_authenticated_source_annotations",
        "valid mixed untouched foreign_app missing_identity stale workflow_path escape \
         no_failure missing_owning_run",
        |aggregate, row| {
            let (fx, host) = if aggregate == "untouched" {
                docs_only_pr(row)
            } else {
                let mut fx = Fixture::new(row);
                fs::create_dir_all(fx.repo.join(".git/info")).unwrap();
                fs::write(fx.repo.join(".git/info/exclude"), ".orbit/\n").unwrap();
                fx.commit_files_on_base(&[("src/contract", "original\n")]);
                git(&fx.repo, &["reset", "--hard", BASE]);
                fx.base_sha = fx.head();
                delete_remote_branch(&fx, BRANCH);
                fx.candidate = fx.commit("src/contract", "broken\n");
                let host = DeliveryHost::new(&fx.repo, TaskStatus::Review);
                host.set_context_files(TASK_ID, &["file:src/contract"]);
                action(
                    &host,
                    "pr_open",
                    &fx.open_input(&fx.candidate, &fx.base_sha),
                )
                .unwrap();
                (fx, host)
            };
            host.script(
                "test_ci_repair",
                json!({"mode":"repair","aggregate":aggregate}),
            );
            let rollup = if aggregate == "mixed" {
                "source_aggregate_mixed"
            } else {
                "source_aggregate"
            };
            script_source_contract_checks(
                &fx,
                &host,
                rollup,
                "test \"$(cat src/contract)\" = fixed",
            );
            let outcome = run_repair_job(&host, auto_fix_input(&fx));
            if aggregate == "missing_owning_run" {
                // [ORB-25027] The stop must still identify the PR.
                let error = failed_job_message(outcome, aggregate);
                assert!(
                    error.contains(&format!("pull request #{PR_NUMBER}")),
                    "{aggregate}: {error}"
                );
                assert!(
                    !error.contains("pull request # cannot"),
                    "{aggregate}: {error}"
                );
                assert!(error.contains("missing owning run"), "{aggregate}: {error}");
                return;
            }
            let repair = host
                .scripted_inputs
                .lock()
                .unwrap()
                .get("test_ci_repair")
                .cloned();
            let attempts = repair_attempts(&host);
            if matches!(aggregate, "valid" | "mixed") {
                let result = outcome.expect(aggregate);
                assert!(result.success, "{aggregate}: {result:?}");
                let head = fx.head();
                assert_green_repair_published(
                    &fx,
                    &host,
                    &result.pipeline["complete_pr"]["merge"],
                    &head,
                    aggregate,
                );
                let handed = repair.expect("one repair runs")["error_message"]
                    .as_str()
                    .unwrap()
                    .to_string();
                assert!(
                    handed.contains("required check 'CodeQL' (check run 7001 of app 57789")
                        && handed.contains("- src/contract:1 [Contract violation]: src/contract must read fixed it reads broken"),
                    "the repair receives the authenticated source diagnostics: {handed}"
                );
                assert_eq!(
                    handed.contains("'CI / test' failed in step `source contract`"),
                    aggregate == "mixed",
                    "a failed workflow job is evidenced beside the aggregate: {handed}"
                );
                let retained = host.validation_log(
                    TASK_ID,
                    &format!("auto-fix/{RUN_ID}/check-annotations-{}.json", fx.candidate),
                );
                assert_eq!(retained["failed_head"], fx.candidate);
                assert_eq!(retained["checks"][0]["check_run"]["id"], 7001);
                assert_eq!(retained["checks"][0]["head_sha"], fx.candidate);
                assert_eq!(attempts.len(), 1, "one repair from the shared budget");
                assert_eq!(attempts[0].head_sha, fx.candidate);
            } else {
                let error = failed_job_message(outcome, aggregate);
                let expected = match aggregate {
                    "untouched" => "name files the candidate did not change",
                    "foreign_app" => "not bound to this pull request",
                    "missing_identity" => "no check run or app identity",
                    "stale" => "does not link that file at head",
                    "workflow_path" | "escape" => "names no repository source path",
                    _ => "no failure annotation naming a source location",
                };
                assert!(
                    error.contains("auto_fix_stopped") && error.contains(expected),
                    "{aggregate}: {error}"
                );
                assert!(repair.is_none(), "{aggregate}: no repair agent runs");
                assert!(attempts.is_empty(), "{aggregate}: no budget is spent");
                assert_candidate_head_unchanged(&fx, aggregate);
            }
            assert_no_merge_or_landing(&fx, &host, TaskStatus::Review, aggregate);
        },
    );
}

/// One commit's workflow run, as `gh api` serves `ci.commit_jobs` and
/// `gh run view --log-failed` serves `ci.job_log`. Absent unless this test
/// plants it, so other rows keep the substitute's ordinary refusal.
fn plant_commit_ci(fx: &Fixture, sha: &str, run_id: u64, conclusion: &str, log: &str) {
    plant_paired_commit_ci(fx, sha, run_id, &[("test", conclusion)], log);
}

/// One push run whose jobs are `(name, conclusion)`; an empty conclusion is
/// a job still running. One log serves every job in the run. Callers that
/// compare diagnostics plant the same text on each commit whose failed job
/// is read.
fn plant_paired_commit_ci(fx: &Fixture, sha: &str, run_id: u64, jobs: &[(&str, &str)], log: &str) {
    let dir = create_commit_ci(fx, sha, run_id);
    fs::write(
        dir.join("runs.json"),
        serde_json::to_vec(&json!({
            "total_count": 1,
            "workflow_runs": [{
                "id": run_id,
                "name": "CI",
                "workflow_id": 1,
                "event": "push",
                "head_sha": sha,
                "head_branch": BASE
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        dir.join("jobs.json"),
        serde_json::to_vec(&jobs_listing(run_id, jobs)).unwrap(),
    )
    .unwrap();
    fs::write(dir.join("log"), log).unwrap();
}

fn create_commit_ci(fx: &Fixture, sha: &str, run_id: u64) -> std::path::PathBuf {
    let dir = fx.forge.join("commit-ci").join(sha);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("run_id"), run_id.to_string()).unwrap();
    dir
}

fn jobs_listing(run_id: u64, jobs: &[(&str, &str)]) -> Value {
    let listed = jobs
        .iter()
        .enumerate()
        .map(|(index, (name, conclusion))| {
            let id = run_id + 1 + u64::try_from(index).unwrap();
            let open = conclusion.is_empty();
            json!({
                "id": id,
                "name": name,
                "status": if open { "in_progress" } else { "completed" },
                "conclusion": if open { Value::Null } else { json!(conclusion) },
                "steps": [{
                    "name": "compile",
                    "conclusion": if *conclusion == "failure" { "failure" } else { "success" }
                }]
            })
        })
        .collect::<Vec<_>>();
    json!({"total_count": jobs.len(), "jobs": listed})
}

/// From PR status read `poll` on, the planted run on `sha` lists `jobs`, or
/// refuses the listing when `jobs` is `None`.
fn stage_commit_jobs(fx: &Fixture, sha: &str, poll: usize, jobs: Option<&[(&str, &str)]>) {
    let dir = fx.forge.join("commit-ci").join(sha);
    let run_id: u64 = fs::read_to_string(dir.join("run_id"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let answer = match jobs {
        Some(jobs) => serde_json::to_vec(&jobs_listing(run_id, jobs)).unwrap(),
        None => b"unreadable".to_vec(),
    };
    fs::write(dir.join(format!("jobs-from-{poll}.json")), answer).unwrap();
}

/// Land one more commit on the base, as another delivery would.
fn land_on_base(fx: &Fixture, label: &str) -> String {
    fx.git(&["checkout", BASE]);
    fs::write(fx.repo.join("base.txt"), format!("{label}\n")).unwrap();
    fx.git(&["add", "base.txt"]);
    fx.git(&["commit", "-m", label]);
    fx.git(&["push", "origin", BASE]);
    fx.git(&["checkout", BRANCH]);
    fx.local_tip(BASE)
}

/// A docs-only commit on the base whose CI skipped the job.
fn land_docs_only_tip(fx: &Fixture) -> String {
    let tip = land_on_base(fx, "docs only");
    plant_commit_ci(fx, &tip, 41, "skipped", "");
    tip
}

/// Two required failures on one pull request. `test` passed on the fork point
/// and on the current tip, so it is the candidate's. `lint` is the sibling:
/// known-red on the tip, also candidate-owned, or green on the tip with no
/// fork-point job.
fn paired_required_base_case(row: &std::path::Path, case: &str) {
    let (fx, host) = opened_review(row);
    let shared = "error[E0433]: cannot find module `broken_base`\n";
    let own = "error[E0433]: cannot find module `different_failure`\n";
    let known_red = case.starts_with("known_red_");
    plant_paired_commit_ci(
        &fx,
        &fx.candidate,
        11,
        &[("test", "failure"), ("lint", "failure")],
        if known_red { shared } else { own },
    );
    let fork_point = fx.local_tip(BASE);
    // The sibling has no successful fork-point job unless every failure is
    // candidate-owned. Known-red does not consult that job. The green-tip
    // sibling must not become candidate-owned because of it.
    let fork_jobs: &[(&str, &str)] = if case.starts_with("candidate_owned_pair") {
        &[("test", "success"), ("lint", "success")]
    } else if case == "known_red_beside_green_base" {
        // `test` failed at the fork point and passes on the tip: its entry
        // stays in the evidence as a passing job, not as an inherited failure.
        &[("test", "failure")]
    } else {
        &[("test", "success")]
    };
    plant_paired_commit_ci(&fx, &fork_point, 51, fork_jobs, "");
    fx.advance_base();
    let tip = fx.local_tip(BASE);
    let tip_jobs: &[(&str, &str)] = if known_red {
        &[("test", "success"), ("lint", "failure")]
    } else {
        &[("test", "success"), ("lint", "success")]
    };
    plant_paired_commit_ci(&fx, &tip, 31, tip_jobs, if known_red { shared } else { "" });
    if case.ends_with("_reserved") {
        reserve_base_update(&host, &fx.candidate, &tip, "inherited");
    }
    let rollup = if matches!(
        case,
        "known_red_before_candidate" | "candidate_beside_green_tip"
    ) {
        "paired_failure_reversed"
    } else {
        "paired_failure"
    };
    fx.script_checks(&[rollup]);
    let input = waited_auto_fix_input(&fx, 15, Some(5));
    let result = super::complete_with_logical_clock(&host, &input);
    let history = host.history(TASK_ID);
    let attempts = pr_auto_fix_attempts(&history, PR_NUMBER).unwrap();
    let base_red = history
        .iter()
        .filter(|entry| entry.event == "pr_auto_fix_base_red")
        .count();
    let refreshed = history
        .iter()
        .any(|entry| entry.event == "pr_auto_fix_base_refresh");
    if known_red {
        let error = result
            .expect_err("known-red sibling admits no repair")
            .to_string();
        assert!(error.contains("base_red"), "{case}: {error}");
        assert!(
            attempts.is_empty(),
            "{case}: known-red base spends no repair attempt"
        );
        assert_eq!(base_red, 1, "{case}: one pr_auto_fix_base_red record");
        assert!(!refreshed, "{case}: known-red base records no refresh");
        if case == "known_red_beside_green_base" {
            let entry = history
                .iter()
                .find(|entry| entry.event == PR_AUTO_FIX_BASE_RED_EVENT)
                .unwrap();
            let record = PrAutoFixBaseRed::from_entry(entry).unwrap();
            assert_eq!(record.path.as_deref(), Some("known_red_base"), "{case}");
            assert_eq!(record.landed_base.as_deref(), Some(tip.as_str()), "{case}");
            let checks = record.checks.as_ref().unwrap();
            assert_eq!(checks.len(), 2, "{case}: both entries retained: {checks:?}");
            let named = |name: &str| {
                checks
                    .iter()
                    .find(|check| check["failed_job"]["name"] == name)
                    .unwrap_or_else(|| panic!("{case}: no {name} entry"))
            };
            assert!(named("test").get("passing_job").is_some(), "{case}");
            assert!(named("test").get("signature").is_none(), "{case}");
            let lint = named("lint");
            assert!(lint.get("passing_job").is_none(), "{case}");
            assert_eq!(lint["base_commit"], tip.as_str(), "{case}");
            assert!(
                lint["signature"]
                    .as_str()
                    .is_some_and(|text| text.contains("broken_base")),
                "{case}: the matching signature stays for shared-base admission: {lint}"
            );
            assert_eq!(record.failing_check_names(), ["lint"], "{case}");
            let note = entry.note.as_deref().unwrap();
            assert!(
                note.contains("'lint' also red on base") && !note.contains("'test'"),
                "{case}: only the red check is named: {note}"
            );
        }
        assert_eq!(fx.remote_tip(BRANCH), fx.candidate);
    } else {
        let error = result
            .expect_err("candidate-owned checks take one repair")
            .to_string();
        assert!(is_check_repair(&error), "{case}: {error}");
        assert_eq!(attempts.len(), 1, "{case}: one ordinary repair");
        assert_eq!(base_red, 0, "{case}: no known-red record");
        assert!(
            !refreshed,
            "{case}: candidate-owned checks record no refresh"
        );
        assert_eq!(fx.remote_tip(BRANCH), fx.candidate);
    }
    assert_no_merge_or_landing(&fx, &host, TaskStatus::Review, case);
}

/// A failed PR cut before a base fix must refresh before repair admission,
/// even without historical CI on its fork point. Current-base failures with
/// the same diagnostic hold instead; a distinct diagnostic still repairs. A
/// failure whose same job passed on the fork point is the candidate's: a
/// green tip does not spend the base update on it, and a base update already
/// reserved for the pull request does not stop its repair. A candidate-owned
/// check beside a known-red sibling records that red base and admits no
/// repair, in either rollup order. Two candidate-owned checks, and a
/// candidate-owned check beside a green tip with no successful fork-point
/// job, still take one ordinary repair and record no base refresh.
#[test]
#[allow(
    clippy::print_stderr,
    reason = "isolated regression rows report their identity and elapsed time"
)]
fn auto_fix_checks_current_base_before_spending_a_repair() {
    auto_fix_table(
        "auto_fix::auto_fix_checks_current_base_before_spending_a_repair",
        "fixed_base red_tip candidate already_current red_tip_older_green red_tip_foreign_green non_push_green incomplete_green fixed_base_older_red fixed_base_exhausted_repairs fixed_base_reserved candidate_green_tip candidate_green_tip_reserved known_red_beside_candidate known_red_before_candidate known_red_beside_green_base candidate_owned_pair candidate_owned_pair_reserved candidate_beside_green_tip auto_fix_does_not_repair_while_the_moved_base_ci_is_open",
        |case, row| {
            let _timer = RowTimer::start(case);
            if case == "auto_fix_does_not_repair_while_the_moved_base_ci_is_open" {
                open_moved_base_ci(row);
                return;
            }
            if matches!(
                case,
                "known_red_beside_candidate"
                    | "known_red_before_candidate"
                    | "known_red_beside_green_base"
                    | "candidate_owned_pair"
                    | "candidate_owned_pair_reserved"
                    | "candidate_beside_green_tip"
            ) {
                paired_required_base_case(row, case);
                return;
            }
            let (fx, host) = opened_review(row);
            let shared = "error[E0433]: cannot find module `broken_base`\n";
            let own = "error[E0433]: cannot find module `different_failure`\n";
            let candidate_only = case.starts_with("candidate_green_tip");
            plant_commit_ci(
                &fx,
                &fx.candidate,
                11,
                "failure",
                if candidate_only { own } else { shared },
            );
            if candidate_only {
                // The fork point's own push run passed the same job,
                // so the head's failure is the candidate's change.
                let fork_point = fx.local_tip(BASE);
                plant_commit_ci(&fx, &fork_point, 51, "success", "");
            }
            if case != "already_current" {
                fx.advance_base();
            }
            let tip = fx.local_tip(BASE);
            plant_commit_ci(
                &fx,
                &tip,
                31,
                if case.starts_with("red_tip") || case == "candidate" {
                    "failure"
                } else {
                    "success"
                },
                if case == "candidate" { own } else { shared },
            );
            let runs_path = fx.forge.join("commit-ci").join(&tip).join("runs.json");
            let mut runs: Value = serde_json::from_slice(&fs::read(&runs_path).unwrap()).unwrap();
            match case {
                "red_tip_older_green" | "fixed_base_older_red" | "red_tip_foreign_green" => {
                    // No jobs exist for this distractor: consulting it
                    // instead of the latest base push cannot pass.
                    let mut distractor = runs["workflow_runs"][0].clone();
                    distractor["id"] = json!(if case == "red_tip_foreign_green" {
                        41
                    } else {
                        21
                    });
                    if case == "red_tip_foreign_green" {
                        distractor["event"] = json!("pull_request");
                    }
                    runs["workflow_runs"]
                        .as_array_mut()
                        .unwrap()
                        .push(distractor);
                    runs["total_count"] = json!(2);
                }
                "non_push_green" => runs["workflow_runs"][0]["event"] = json!("pull_request"),
                "incomplete_green" => runs["total_count"] = json!(101),
                _ => {}
            }
            fs::write(runs_path, serde_json::to_vec(&runs).unwrap()).unwrap();
            if case == "fixed_base_exhausted_repairs" {
                seed_spent(&host, 1, PrAutoFixBlocker::FailedChecks, RUN_ID);
            }
            if case.ends_with("_reserved") {
                reserve_base_update(&host, &fx.candidate, &tip, "inherited");
            }
            fx.script_checks(
                if case.starts_with("fixed_base") && case != "fixed_base_reserved" {
                    &["failure", "success"]
                } else {
                    &["failure"]
                },
            );
            let input = waited_auto_fix_input(&fx, 15, Some(5));
            let result = super::complete_with_logical_clock(&host, &input);
            let attempts = repair_attempts(&host);
            match case {
                "fixed_base" | "fixed_base_older_red" | "fixed_base_exhausted_repairs" => {
                    let output = result.expect("refresh stale branch without repair");
                    assert!(
                        attempts.len()
                            == if case == "fixed_base_exhausted_repairs" {
                                PR_AUTO_FIX_BUDGET as usize
                            } else {
                                0
                            },
                        "a base refresh spends no repair attempt"
                    );
                    let refreshed = fx.remote_tip(BRANCH);
                    assert_ne!(refreshed, fx.candidate);
                    assert_eq!(git(&fx.repo, &["merge-base", &tip, &refreshed]), tip);
                    assert_eq!(output["merge"]["head_sha"], refreshed);
                    assert!(
                        host.history(TASK_ID)
                            .iter()
                            .any(|entry| entry.event == "pr_auto_fix_base_refresh")
                    );
                }
                "red_tip" | "red_tip_older_green" | "red_tip_foreign_green" => {
                    let error = result.expect_err("current base is known red").to_string();
                    assert!(error.contains("base_red"), "{error}");
                    assert!(
                        attempts.is_empty(),
                        "known-red base spends no repair attempt"
                    );
                    assert_eq!(
                        host.history(TASK_ID)
                            .iter()
                            .filter(|entry| entry.event == "pr_auto_fix_base_red")
                            .count(),
                        1,
                        "repeated known-red polls keep a single decision record"
                    );
                    assert_eq!(fx.remote_tip(BRANCH), fx.candidate);
                }
                "fixed_base_reserved" => {
                    let error = result.expect_err("one cumulative base update").to_string();
                    assert!(error.contains("base update budget is spent"), "{error}");
                    assert!(attempts.is_empty());
                    assert_eq!(fx.remote_tip(BRANCH), fx.candidate);
                }
                _ => {
                    let error = result.expect_err("candidate needs repair").to_string();
                    assert!(is_check_repair(&error), "{case}: {error}");
                    assert_eq!(attempts.len(), 1, "{case}: ordinary repair admission");
                    assert_eq!(fx.remote_tip(BRANCH), fx.candidate);
                    assert!(
                        !host
                            .history(TASK_ID)
                            .iter()
                            .any(|entry| entry.event == "pr_auto_fix_base_refresh"),
                        "{case}: a candidate failure spends no base refresh"
                    );
                }
            }
            assert_no_merge_or_landing(&fx, &host, TaskStatus::Review, case);
        },
    );
}

/// The advanced base's same job, still running: GitHub leaves `conclusion`
/// null until the job finishes. No log is planted, because an open job has
/// none and a hold must not read one.
fn plant_open_commit_ci(fx: &Fixture, sha: &str, run_id: u64) {
    let dir = create_commit_ci(fx, sha, run_id);
    fs::write(
        dir.join("runs.json"),
        format!(r#"{{"workflow_runs":[{{"id":{run_id},"name":"CI"}}]}}"#),
    )
    .unwrap();
    fs::write(
        dir.join("jobs.json"),
        format!(
            r#"{{"jobs":[{{"id":{},"name":"test","status":"in_progress","conclusion":null,"steps":[]}}]}}"#,
            run_id + 1
        ),
    )
    .unwrap();
}

/// An unmoved base whose own job fails the same way spends no repair attempt
/// and stops base-red at the completion deadline, and an optional check that
/// also fails beside it, with no job of its own, does not end that hold. A
/// failure the base does not fail that way is still admitted from the same
/// budget. A provider-side head need not be fetched to recognize matching
/// current-base diagnostics from authenticated CI jobs.
#[test]
fn auto_fix_waits_for_an_unmoved_red_base_and_repairs_a_candidate_failure() {
    auto_fix_table(
        "auto_fix::auto_fix_waits_for_an_unmoved_red_base_and_repairs_a_candidate_failure",
        "red_base red_base_beside_optional candidate unfetched_head",
        |case, row| {
            let (fx, host) = opened_review(row);
            let shared = "error[E0433]: cannot find module `broken_base`\n\
                ##[error]Process completed with exit code 101.\n";
            let candidate_only = "error[E0433]: cannot find module `candidate_only`\n\
                ##[error]Process completed with exit code 101.\n";
            // A provider-side branch update: the PR head exists only
            // on the remote, so no local git command can read it.
            let head = if case == "unfetched_head" {
                let remote = fx.forge.join("remote.git");
                let remote = path_str(&remote);
                let tree = format!("{}^{{tree}}", fx.candidate);
                let update = git(
                    &fx.repo,
                    &[
                        // The bare remote has no configured identity.
                        "-c",
                        "user.name=Provider",
                        "-c",
                        "user.email=provider@example.invalid",
                        "--git-dir",
                        remote,
                        "commit-tree",
                        &tree,
                        "-p",
                        &fx.candidate,
                        "-m",
                        "provider update",
                    ],
                );
                git(
                    &fx.repo,
                    &[
                        "--git-dir",
                        remote,
                        "update-ref",
                        &format!("refs/heads/{BRANCH}"),
                        &update,
                    ],
                );
                update
            } else {
                fx.candidate.clone()
            };
            plant_commit_ci(
                &fx,
                &head,
                11,
                "failure",
                if case == "candidate" {
                    candidate_only
                } else {
                    shared
                },
            );
            plant_commit_ci(
                &fx,
                &fx.base_sha,
                21,
                if case == "candidate" {
                    "success"
                } else {
                    "failure"
                },
                shared,
            );
            // The optional `coverage` failure rides in the same rollup
            // as the required `test` failure and has no job to read.
            let rollup = if case == "red_base_beside_optional" {
                "mixed_failure"
            } else {
                "failure"
            };
            fx.script_checks(&[rollup]);
            let mut input = waited_auto_fix_input(&fx, 15, Some(5));
            if case == "unfetched_head" {
                // No published pin, so the provider's head is the one
                // the watcher repairs.
                input.as_object_mut().unwrap().remove("published_head_sha");
            }
            let reads_before = fx.status_reads();
            let error = action(&host, "pr_complete", &input)
                .expect_err(case)
                .to_string();
            let attempts = repair_attempts(&host);
            let polls = fx.status_reads() - reads_before;
            if case != "candidate" {
                assert!(
                    error.contains("auto_fix_stopped")
                        && error.contains("base_red")
                        && error.contains(&fx.base_sha)
                        && !error.contains("timed out"),
                    "{case}: {error}"
                );
                assert!(
                    !is_check_repair(&error),
                    "{case}: no repair handoff: {error}"
                );
                assert!(attempts.is_empty(), "{case}: no attempt is spent");
                assert!(
                    polls >= 2,
                    "{case}: waits for the base before the deadline ({polls} polls)"
                );
            } else {
                assert!(is_check_repair(&error), "{case}: {error}");
                let evidence = "candidate_only";
                assert!(
                    error.contains(&format!("error[e0433]: cannot find module `{evidence}`")),
                    "{case}: the head signature is the repair evidence: {error}"
                );
                assert_eq!(attempts.len(), 1, "{case}: one repair is admitted");
                assert_eq!(attempts[0].budget, PR_AUTO_FIX_BUDGET);
                assert_eq!(attempts[0].head_sha, head, "{case}");
                assert_eq!(polls, 1, "{case}: a repairable failure does not wait");
            }
            assert_eq!(fx.head(), fx.candidate, "{case}");
            assert_nothing_landed(&fx, &host, TaskStatus::Review, case);
        },
    );
}

/// [ORB-25510] An admitted check repair leaves the failure it was handed on
/// the task, typed, with the same signature its handoff names: a repair that
/// cannot clear the head holds the run in run state only, and admission
/// reads this record to prove a sweep repair of the base shares the failure.
#[test]
fn admitted_check_repair_records_the_head_failure_it_was_handed() {
    auto_fix_table(
        "auto_fix::admitted_check_repair_records_the_head_failure_it_was_handed",
        "green_base",
        |case, row| {
            let (fx, host) = docs_only_pr(row);
            let log = "error: source failure\n --> src/contract:1:1\n";
            plant_head_and_base_ci(&fx, log, ("success", log));
            fx.script_checks(&["failure"]);
            let reads = fx.status_reads();
            let error = action(
                &host,
                "pr_complete",
                &waited_auto_fix_input(&fx, 15, Some(5)),
            )
            .expect_err(case)
            .to_string();
            assert!(is_check_repair(&error), "{case}: {error}");
            assert_eq!(repair_attempts(&host).len(), 1, "{case}");
            assert_eq!(fx.status_reads() - reads, 1, "{case}");
            assert!(
                !host
                    .history(TASK_ID)
                    .iter()
                    .any(|entry| entry.event == "pr_auto_fix_base_red"),
                "{case}"
            );
            let records = host
                .history(TASK_ID)
                .iter()
                .filter_map(PrAutoFixHeadFailure::from_entry)
                .collect::<Vec<_>>();
            assert_eq!(records.len(), 1, "{case}: one typed record: {records:?}");
            let record = &records[0];
            assert_eq!(record.failed_head, fx.candidate, "{case}");
            assert_eq!(record.pr_number, PR_NUMBER, "{case}");
            assert_eq!(record.checks.len(), 1, "{case}: {record:?}");
            let check = &record.checks[0];
            assert!(!check.signature.is_empty(), "{case}: {record:?}");
            assert!(
                error.contains(&format!("with signature `{}`", check.signature)),
                "{case}: the record keeps the signature the repair was handed: {error}"
            );
        },
    );
}

/// A provider-reported mergeable head still needs its own green required CI.
/// Base attribution cannot turn a latest failing check into permission to merge.
#[test]
fn regression_latest_required_failure_blocks_merge_until_passing_head_rerun() {
    auto_fix_table(
        "auto_fix::regression_latest_required_failure_blocks_merge_until_passing_head_rerun",
        "clean_failure unstable_failure stale_rollup",
        |case, row| {
            let (fx, host) = docs_pr_with_older_green_base(row);
            fx.script_checks(&[if case == "stale_rollup" {
                "success"
            } else {
                case
            }]);
            // The head's history keeps the failed run after a rerun replaces
            // it in the rollup.
            let required = |conclusion: &str| required_test_check(&fx, conclusion, &["test"]);
            fx.write_forge(
                "required-policy",
                json!({"data":{"repository":required("FAILURE")}}).to_string(),
            );
            let input = fx.complete_ungated_input();
            let error = action(&host, "pr_complete", &input).expect_err(case);
            assert!(
                error.to_string().contains("required check 'test' failed"),
                "{case}: {error}"
            );
            assert!(
                fx.merge_requests().is_empty(),
                "{case}: red head must never merge"
            );
            assert_candidate_head_unchanged(&fx, case);
            for unpassed in ["SKIPPED", "NEUTRAL"] {
                fx.write_forge(
                    "required-policy",
                    json!({"data":{"repository":required(unpassed)}}).to_string(),
                );
                let mut immediate = input.clone();
                immediate["max_wait_seconds"] = json!(0);
                action(&host, "pr_complete", &immediate)
                    .expect_err("a skipped or neutral rerun did not pass the failed check");
                assert!(
                    fx.merge_requests().is_empty(),
                    "{case}: {unpassed} cannot clear the failed check"
                );
            }
            fx.write_forge(
                "required-policy",
                json!({"data":{"repository":required("SUCCESS")}}).to_string(),
            );
            fx.script_checks(&["success"]);
            let result = action_ok(&host, "pr_complete", &input);
            assert_eq!(result["merge"]["merged"], true, "{case}");
            assert_landed_exactly(&fx, &host, &fx.candidate, case);
        },
    );
}

/// The required-check read of `fx.candidate` with one required `test` run
/// concluding `conclusion`, and `failed` naming every check with a failed run
/// on that head, superseded runs included.
fn required_test_check(fx: &Fixture, conclusion: &str, failed: &[&str]) -> Value {
    json!({
        "pullRequest":{"headRefOid":fx.candidate,"commits":{"nodes":[{"commit":{
            "oid":fx.candidate,"statusCheckRollup":{"contexts":{
                "pageInfo":{"hasNextPage":false},"nodes":[{
                    "name":"test","isRequired":true,"status":"COMPLETED","conclusion":conclusion,
                    "checkSuite":{"app":{"databaseId":1},"workflowRun":null}
                }]
            }},
            "checkSuites":{"pageInfo":{"hasNextPage":false},"nodes":[{
                "app":{"databaseId":1},"workflowRun":null,"checkRuns":{
                "pageInfo":{"hasNextPage":false},
                "nodes":failed.iter().map(|name| json!({"name":name})).collect::<Vec<_>>()
            }}]}
        }}]}}
    })
}

/// [ORB-20615] A docs-only head reports its required check skipped, and
/// branch protection calls the PR mergeable. With no failed run of that check
/// on the head, completion merges it; a failure of another check does not
/// count. History the provider truncated proves nothing and still refuses.
#[test]
fn regression_never_failed_skipped_required_check_merges_mergeable_head() {
    auto_fix_table(
        "auto_fix::regression_never_failed_skipped_required_check_merges_mergeable_head",
        "skipped neutral truncated_history",
        |case, row| {
            let (fx, host) = docs_only_pr(row);
            let conclusion = if case == "neutral" {
                "neutral"
            } else {
                "skipped"
            };
            fx.script_checks(&[conclusion]);
            let mut required = required_test_check(&fx, &conclusion.to_uppercase(), &["coverage"]);
            if case == "truncated_history" {
                required["pullRequest"]["commits"]["nodes"][0]["commit"]["checkSuites"]["pageInfo"]
                    ["hasNextPage"] = json!(true);
            }
            fx.write_forge(
                "required-policy",
                json!({"data":{"repository":required}}).to_string(),
            );
            let mut input = fx.complete_ungated_input();
            input["max_wait_seconds"] = json!(0);
            if case == "truncated_history" {
                let error = action(&host, "pr_complete", &input).expect_err(case);
                assert!(
                    error.to_string().contains("has no successful run"),
                    "{case}: {error}"
                );
                assert!(fx.merge_requests().is_empty(), "{case}");
                return;
            }
            let result = action_ok(&host, "pr_complete", &input);
            assert_eq!(result["merge"]["merged"], true, "{case}: {result}");
            assert_landed_exactly(&fx, &host, &fx.candidate, case);
        },
    );
}

/// Independent recovery still records suspicion, once per exact failure even
/// when a later poll observes a newer base tip.
#[test]
fn regression_base_suspect_history_deduplicates_across_base_tips() {
    isolated(
        "auto_fix::regression_base_suspect_history_deduplicates_across_base_tips",
        |row| {
            let (fx, host) = docs_pr_with_older_green_base(row);
            script_workspace_checkpoint(&fx, &host);
            host.script(
                "test_final_decision",
                json!({"decision":"escalate","diagnosis":"source failure","human_action":"repair"}),
            );
            let mut input = waited_auto_fix_input(&fx, 0, None);
            input["auto_fix"] = json!(false);
            for run in [RUN_ID, "jrun-new-base"] {
                if run != RUN_ID {
                    fx.advance_base();
                    host.set_status(TASK_ID, TaskStatus::Review);
                }
                let result = run_job(
                    &host,
                    completion_with_final_recovery(&input, true),
                    &green_base_hold_activities(),
                    run,
                    json!({"task_ids":[TASK_ID]}),
                    None,
                );
                assert!(
                    !matches!(&result, Ok(outcome) if outcome.success),
                    "{run}: {result:?}"
                );
                assert!(!scripted_ran(&host, "test_final_decision"));
                assert_eq!(
                    host.history(TASK_ID)
                        .iter()
                        .filter(|entry| entry.event == "ci_base_suspect")
                        .count(),
                    1,
                    "one suspicion per head/check/signature, including a new base tip"
                );
                assert!(fx.merge_requests().is_empty());
            }
        },
    );
}

/// A known-red-base hold survives the public job boundary, including a
/// conflicting PR and configured recovery hooks. Source suspicion instead
/// admits repair without granting merge permission.
#[test]
fn base_check_holds_never_dispatch_candidate_recovery() {
    auto_fix_table(
        "auto_fix::base_check_holds_never_dispatch_candidate_recovery",
        "suspect red dirty_suspect dirty_red held_then_dirty candidate",
        |case, row| {
            let (fx, host) = docs_only_pr(row);
            let log = if case == "candidate" {
                "error: candidate failure\n --> README.md:1:1\n"
            } else {
                "error: source failure\n --> src/contract:1:1\n"
            };
            let base_result = if case.ends_with("red") {
                "failure"
            } else {
                "success"
            };
            plant_head_and_base_ci(&fx, log, (base_result, log));
            if case == "suspect" {
                let candidate_dir = fx.forge.join("commit-ci").join(&fx.candidate);
                rewrite_forge_json(&candidate_dir.join("jobs.json"), |jobs| {
                    jobs["jobs"][0]["started_at"] = json!("2026-10-27T04:59:00Z");
                    jobs["jobs"][0]["completed_at"] = json!("2026-10-27T05:00:00Z");
                });
                rewrite_forge_json(&candidate_dir.join("runs.json"), |runs| {
                    runs["workflow_runs"][0]["run_attempt"] = json!(1);
                    runs["workflow_runs"][0]["run_started_at"] = json!("2026-10-27T04:59:00Z");
                });
            }
            fx.script_checks(if case == "held_then_dirty" {
                &["failure", "dirty_failure"]
            } else if case.starts_with("dirty_") {
                &["dirty_failure"]
            } else {
                &["failure"]
            });
            let context = host.task(TASK_ID).context_files;
            let input = waited_auto_fix_input(&fx, 15, Some(5));
            arm_unexpected_actions(
                &host,
                &[
                    "unexpected_step",
                    "unexpected_conflict",
                    "unexpected_final",
                    "unexpected_failure",
                ],
            );
            script_repair_checkpoint(&fx, &host);
            let mut job = job_asset(json!([
                {"id":"commit", "target":"activity:checkpoint", "recovery_activity":"step_failure_recovery"},
                {"id":"complete_pr", "target":"activity:pr_complete", "recovery_activity":"pr_conflict_recovery", "default_input":input,
                 "retry":{"max_attempts":if case.ends_with("red") { 2 } else { 1 },"initial_backoff_ms":1}}
            ]));
            job.failure_activity = Some("unexpected_failure".into());
            job.final_recovery_activity = Some("unexpected_final".into());
            let result = run_job(
                &host,
                job,
                &[
                    ("checkpoint", "test_checkpoint"),
                    ("pr_complete", "pr_complete"),
                    ("step_failure_recovery", "unexpected_step"),
                    ("pr_conflict_recovery", "unexpected_conflict"),
                    ("unexpected_final", "unexpected_final"),
                    ("unexpected_failure", "unexpected_failure"),
                ],
                RUN_ID,
                json!({}),
                None,
            );
            if case == "dirty_suspect" {
                let error = result.expect_err(case).to_string();
                assert!(
                    error.contains("branch has merge conflicts"),
                    "{case}: {error}"
                );
                assert!(
                    repair_attempts(&host).len() == 1,
                    "a green-base source failure admits one check repair even beside a reported conflict"
                );
                assert_no_unexpected_ran(
                    &host,
                    &["unexpected_step", "unexpected_conflict", "unexpected_final"],
                    case,
                );
                assert!(
                    !scripted_ran(&host, "unexpected_failure"),
                    "{case}: an unrepairable conflict is a delivery hold, not a failure for the handler"
                );
                assert!(
                    !host
                        .history(TASK_ID)
                        .iter()
                        .any(|entry| entry.event == "pr_auto_fix_base_red")
                );
                assert_nothing_landed(&fx, &host, TaskStatus::Review, case);
                return;
            }
            if !case.ends_with("red") {
                assert!(
                    scripted_ran(&host, "unexpected_step")
                        || scripted_ran(&host, "unexpected_conflict"),
                    "{case}: candidate checks still dispatch recovery: {result:?}"
                );
                assert!(
                    !host
                        .history(TASK_ID)
                        .iter()
                        .any(|entry| entry.event == "pr_auto_fix_base_red"),
                    "{case}: suspicion must not be recorded as a known-red base: {result:?}"
                );
                assert!(
                    fx.merge_requests().is_empty(),
                    "{case}: recovery grants no merge"
                );
                if !case.starts_with("dirty_") {
                    // The stub recovery makes no edit, so completion retries
                    // on the unchanged head; on the then-dirty row that retry
                    // also admits the conflict repair. The source (failed
                    // checks) repair itself is still admitted exactly once.
                    assert_eq!(
                        repair_attempts(&host)
                            .iter()
                            .filter(|attempt| attempt.blocker == PrAutoFixBlocker::FailedChecks)
                            .count(),
                        1,
                        "{case}: one source repair"
                    );
                }
                return;
            }
            let error = result.expect_err(case);
            assert_eq!(
                error.failure_code(),
                "delivery_base_checks_pending",
                "{case}: {error}"
            );
            assert!(
                matches!(error, DispatchError::DeliveryRefused { .. }),
                "{case}: typed hold"
            );
            assert!(repair_attempts(&host).is_empty(), "{case}");
            assert!(
                fx.status_reads() >= 2,
                "{case}: poll the base before holding"
            );
            assert_no_unexpected_ran(
                &host,
                &[
                    "unexpected_step",
                    "unexpected_conflict",
                    "unexpected_final",
                    "unexpected_failure",
                ],
                case,
            );
            assert_no_context_widening(&host, &context, case);
            assert_eq!(fx.head(), fx.candidate, "{case}: no repair commit");
            assert_eq!(
                fx.remote_tip(BRANCH),
                fx.candidate,
                "{case}: no repair push"
            );
            assert_eq!(
                fs::read_to_string(fx.repo.join("src/contract")).unwrap(),
                "broken\n",
                "{case}: cited file unchanged"
            );
            assert_nothing_landed(&fx, &host, TaskStatus::Review, case);
            assert!(
                host.history(TASK_ID)
                    .iter()
                    .any(|entry| entry.event == "pr_auto_fix_base_red"),
                "{case}"
            );
        },
    );
}

/// A base that moved to a commit whose same job has not concluded is still
/// the inherited failure. That poll admits no repair: the attempt waits until
/// the tip job finishes, when a success can refresh and a failure can be
/// judged on its own. Labelled row of
/// `auto_fix_checks_current_base_before_spending_a_repair`.
fn open_moved_base_ci(row: &std::path::Path) {
    let case = "auto_fix_does_not_repair_while_the_moved_base_ci_is_open";
    let (fx, host) = opened_review(row);
    let shared = "error[E0433]: cannot find module `broken_base`\n\
                    ##[error]Process completed with exit code 101.\n";
    plant_shared_base_failure(&fx, shared);
    fx.advance_base();
    let tip = fx.local_tip(BASE);
    assert_ne!(tip, fx.base_sha, "the base commit moved");
    assert_eq!(fx.remote_tip(BASE), tip);
    plant_open_commit_ci(&fx, &tip, 31);
    fx.script_checks(&["failure"]);
    let input = waited_auto_fix_input(&fx, 15, Some(5));
    let reads_before = fx.status_reads();
    // The prerequisite clock and the poll wait advance together, so
    // the hold reaches its deadline without a wall-clock sleep.
    let error = super::complete_with_logical_clock(&host, &input)
        .expect_err(case)
        .to_string();
    let attempts = repair_attempts(&host);
    assert!(
        error.contains("auto_fix_stopped")
            && error.contains("base_red")
            && error.contains(&tip)
            && error.contains("has not concluded"),
        "{case}: {error}"
    );
    assert!(
        !is_check_repair(&error),
        "{case}: no repair handoff: {error}"
    );
    assert!(
        attempts.is_empty(),
        "{case}: no repair attempt is spent: {attempts:?}"
    );
    assert!(
        fx.status_reads() - reads_before >= 2,
        "{case}: the open tip is held across polls, not repaired on the first"
    );
    assert_no_merge_or_landing(&fx, &host, TaskStatus::Review, case);
    assert_eq!(fx.head(), fx.candidate, "{case}");
    assert_eq!(fx.remote_tip(BASE), tip, "{case}");
}

/// [ORB-18370] A required failure the base already fails the same way is
/// never handed to a repair agent while the moved base cannot prove it
/// fixed. A tip whose CI skipped the job (a docs-only commit) is read back
/// along the base's first-parent history: a green commit refreshes the PR,
/// a same-signature red one holds as known-red, and nothing within the bound
/// holds. A pending tip holds, keeps holding through a poll whose tip or
/// fork-point jobs cannot be read (the 2026-10-25 admissions), and refreshes
/// once its jobs pass. None of these spends a repair attempt.
#[test]
#[allow(
    clippy::print_stderr,
    reason = "isolated regression rows report their identity and elapsed time"
)]
fn auto_fix_holds_an_inherited_failure_until_the_base_proves_it() {
    auto_fix_table(
        "auto_fix::auto_fix_holds_an_inherited_failure_until_the_base_proves_it",
        "skipped_tip_green_parent skipped_tip_red_parent skipped_tip_unproven pending_tip_unreadable_tip pending_tip_stays_red pending_tip_new_red pending_tip_passing_sibling pending_tip_new_signature pending_tip_unreadable_fork_point pending_tip_unreadable_fork_point:legacy_rich pending_tip_unreadable_fork_point:legacy_minimal pending_tip_unreadable_fork_point:typed_conflicting_note",
        |case, row| {
            let _timer = RowTimer::start(case);
            inherited_failure_case(row, case);
        },
    );
}

fn inherited_failure_case(row: &std::path::Path, case: &str) {
    let (case, storage) = case.split_once(':').unwrap_or((case, "typed"));
    let (fx, host) = opened_review(row);
    let host = std::rc::Rc::new(host);
    let shared = "error[E0433]: cannot find module `broken_base`\n";
    let pair = case.starts_with("pending_tip");
    // The tip stays red on both checks; `pending_tip_new_red` first reads only
    // `test` failing on the pull request, then `lint` as well, all on the
    // same head and base commits. `pending_tip_passing_sibling` reads the same
    // polls, but the tip passes `lint` while its fork point failed it: the
    // evidence keeps `lint` as a passing job, which proves no failure.
    let stays_red = matches!(
        case,
        "pending_tip_stays_red"
            | "pending_tip_new_red"
            | "pending_tip_passing_sibling"
            | "pending_tip_new_signature"
    );
    let failing: &[(&str, &str)] = if pair {
        &[("test", "failure"), ("lint", "failure")]
    } else {
        &[("test", "failure")]
    };
    plant_paired_commit_ci(&fx, &fx.candidate, 11, failing, shared);
    // The fork point fails the same way: the head's failure is inherited.
    let fork_point = fx.local_tip(BASE);
    plant_paired_commit_ci(&fx, &fork_point, 21, failing, shared);
    let mut green = None;
    let tip = match case {
        "skipped_tip_green_parent" => {
            let fixed = land_on_base(&fx, "fix the base");
            plant_commit_ci(&fx, &fixed, 31, "success", "");
            green = Some(fixed);
            land_docs_only_tip(&fx)
        }
        "skipped_tip_red_parent" => land_docs_only_tip(&fx),
        "skipped_tip_unproven" => {
            // More commits with no run of the job than the read covers.
            for commit in 0..8 {
                land_on_base(&fx, &format!("no ci {commit}"));
            }
            land_docs_only_tip(&fx)
        }
        _ => {
            let tip = land_on_base(&fx, "fix the base");
            plant_paired_commit_ci(&fx, &tip, 31, &[("test", ""), ("lint", "")], "");
            if case == "pending_tip_unreadable_tip" {
                stage_commit_jobs(&fx, &tip, 2, None);
            } else {
                stage_commit_jobs(&fx, &fork_point, 2, None);
                stage_commit_jobs(&fx, &fork_point, 3, Some(failing));
            }
            if !stays_red {
                stage_commit_jobs(
                    &fx,
                    &tip,
                    3,
                    Some(&[("test", "success"), ("lint", "success")]),
                );
                green = Some(tip.clone());
            } else {
                let tip_jobs: &[(&str, &str)] = if case == "pending_tip_passing_sibling" {
                    &[("test", "failure"), ("lint", "success")]
                } else {
                    failing
                };
                stage_commit_jobs(&fx, &tip, 3, Some(tip_jobs));
                fs::write(fx.forge.join("commit-ci").join(&tip).join("log"), shared).unwrap();
                if case == "pending_tip_new_signature" {
                    // A rerun on the same commits fails differently, on the
                    // pull request and on the base alike, from the fifth read.
                    for sha in [&fx.candidate, &fork_point, &tip] {
                        fs::write(
                            fx.forge.join("commit-ci").join(sha).join("log-from-5"),
                            "error[E0599]: no method named `reran_base`\n",
                        )
                        .unwrap();
                    }
                }
            }
            tip
        }
    };
    let rollup = if pair { "paired_failure" } else { "failure" };
    // The refreshed head passes on the status read after the refresh: the
    // first poll for a skipped tip, the third for a pending one.
    match (&green, pair) {
        (Some(_), true) => fx.script_checks(&[rollup, rollup, rollup, "success"]),
        (Some(_), false) => fx.script_checks(&[rollup, "success"]),
        (None, _) if matches!(case, "pending_tip_new_red" | "pending_tip_passing_sibling") => {
            fx.script_checks(&["failure", "failure", "failure", rollup]);
        }
        (None, _) => fx.script_checks(&[rollup]),
    }
    if case == "skipped_tip_green_parent" {
        host.require_commands(&[&format!(
            "test \"$(git ls-remote origin refs/heads/{BRANCH} | cut -f1)\" = {}",
            fx.candidate
        )]);
    }
    let input = waited_auto_fix_input(&fx, 30, Some(5));
    let reads_before = fx.status_reads();
    let clock = Rc::new(Cell::new(1_000_000_u64));
    let stored = std::rc::Rc::new(std::cell::RefCell::new(None));
    let stored_on_wait = std::rc::Rc::clone(&stored);
    let waiting_host = std::rc::Rc::clone(&host);
    let storage_on_wait = storage.to_owned();
    let legacy_rich = json!({"failed_head": fx.candidate, "landed_base": tip,
        "base_branch": BASE, "source": "latest_push", "path": "known_red_base",
        "checks": [{"base_commit": fork_point}]})
    .to_string();
    let result = complete_with_retry_probe(&host, &input, &clock, move |_, _| {
        if stored_on_wait.borrow().is_some() || storage_on_wait == "typed" {
            return;
        }
        // Reopen exactly the state an older process would have left,
        // before the next poll loses access to fork-point evidence.
        let mut history = waiting_host.history.lock().unwrap();
        let entry = history
            .get_mut(TASK_ID)
            .unwrap()
            .iter_mut()
            .find(|entry| entry.event == PR_AUTO_FIX_BASE_RED_EVENT)
            .unwrap();
        let record = PrAutoFixBaseRed::from_entry(entry).unwrap();
        assert!(matches!(
            entry.decision,
            Some(TaskDecision::PrAutoFixBaseRed(_))
        ));
        assert_eq!(
            entry.note.as_deref(),
            Some(record.history_note().as_str()),
            "new notes are the one-line summary of the decision"
        );
        match storage_on_wait.as_str() {
            "legacy_rich" => {
                entry.note = Some(legacy_rich.clone());
                entry.decision = None;
            }
            "legacy_minimal" => {
                entry.note = Some(serde_json::to_string(&record).unwrap());
                entry.decision = None;
            }
            "typed_conflicting_note" => {
                entry.note = Some(
                    json!({"failed_head": "other-head", "reason": "diagnostic only"}).to_string(),
                );
            }
            _ => panic!("unknown storage {storage_on_wait}"),
        }
        *stored_on_wait.borrow_mut() = Some(entry.clone());
    });
    let polls = fx.status_reads() - reads_before;
    let history = host.history(TASK_ID);
    let attempts = repair_attempts(&host);
    assert!(
        attempts.is_empty(),
        "{case}: an inherited failure spends no repair attempt: {attempts:?} {result:?}"
    );
    let base_red = history
        .iter()
        .filter_map(PrAutoFixBaseRed::from_entry)
        .collect::<Vec<_>>();
    if let Some(stored) = stored.borrow().as_ref() {
        assert!(
            history.iter().any(|entry| entry == stored),
            "{storage}: no legacy rewrite"
        );
    }
    for entry in history
        .iter()
        .filter(|entry| entry.event == PR_AUTO_FIX_BASE_RED_EVENT)
    {
        let record = PrAutoFixBaseRed::from_entry(entry).unwrap();
        assert_eq!(
            record.failed_head, fx.candidate,
            "{storage}: only the recorded head is held"
        );
        if storage == "typed" {
            assert_eq!(
                entry.decision,
                Some(TaskDecision::PrAutoFixBaseRed(record.clone())),
                "the decision is the full record"
            );
            let note = entry.note.as_deref().unwrap();
            assert_eq!(note, record.history_note());
            assert!(
                !note.contains('\n') && note.chars().count() <= 200,
                "the note is one short line, not the evidence: {note}"
            );
            assert!(
                serde_json::from_str::<Value>(note).is_err(),
                "the note does not restate the record as JSON: {note}"
            );
        }
    }
    let refresh = history
        .iter()
        .find(|entry| entry.event == "pr_auto_fix_base_refresh")
        .and_then(|entry| serde_json::from_str::<Value>(entry.note.as_deref()?).ok());
    if let Some(green) = green {
        let output = result.unwrap_or_else(|error| panic!("{case}: refreshed: {error}"));
        let refresh = refresh.unwrap_or_else(|| panic!("{case}: a base refresh is recorded"));
        let refreshed = fx.remote_tip(BRANCH);
        assert_ne!(refreshed, fx.candidate, "{case}");
        assert_eq!(output["merge"]["head_sha"], refreshed, "{case}");
        if case == "skipped_tip_green_parent" {
            assert_validated_head(&host, &refreshed, case);
        }
        assert_eq!(
            git(&fx.repo, &["merge-base", &tip, &refreshed]),
            tip,
            "{case}: the refresh includes the reserved tip"
        );
        let parents = git(&fx.repo, &["rev-list", "--parents", "-n", "1", &refreshed]);
        assert_eq!(
            parents.split_whitespace().collect::<Vec<_>>(),
            vec![refreshed.as_str(), fx.candidate.as_str(), tip.as_str()],
            "{case}: refresh is one merge, preserving the original head"
        );
        for check in refresh["checks"].as_array().unwrap() {
            assert_eq!(
                check["base_commit"], green,
                "{case}: the refresh names the newest commit whose job passed: {refresh}"
            );
        }
        if pair {
            assert!(
                base_red.len() == 1 && polls >= 4,
                "{case}: the pending tip held across polls ({polls}) before it passed: {base_red:?}"
            );
        }
    } else {
        let error = result
            .expect_err("an unproven base admits no repair")
            .to_string();
        assert!(
            error.contains("auto_fix_stopped") && error.contains("base_red"),
            "{case}: {error}"
        );
        assert!(!is_check_repair(&error), "{case}: {error}");
        assert!(refresh.is_none(), "{case}: no green base, no refresh");
        if case == "pending_tip_new_red" {
            // A later poll proves `lint` red on the same head and base commits:
            // its proof is retained beside the earlier `test` proof, once.
            let proven = base_red
                .iter()
                .filter(|record| record.retains_failure_evidence())
                .collect::<Vec<_>>();
            assert_eq!(
                proven
                    .iter()
                    .map(|record| record.failing_check_names())
                    .collect::<Vec<_>>(),
                [vec!["test"], vec!["lint", "test"]],
                "{case}: the new red check is retained once: {base_red:?}"
            );
            assert!(polls >= 5, "{case}: the new proof was repeated ({polls})");
            for record in proven {
                assert_eq!(record.failed_head, fx.candidate, "{case}");
                assert_eq!(record.landed_base.as_deref(), Some(tip.as_str()), "{case}");
                for check in record.checks.as_ref().unwrap() {
                    assert_eq!(check["base_commit"], tip.as_str(), "{case}: {check}");
                    assert!(
                        check["signature"]
                            .as_str()
                            .is_some_and(|text| text.contains("broken_base")),
                        "{case}: {check}"
                    );
                }
            }
        } else if case == "pending_tip_passing_sibling" {
            // A later poll sees `lint` red on the pull request, but the tip
            // passes it: the entry carries no signature and proves no red
            // check. The signed `test` proof is unchanged, so no second
            // known-red proof is written for it.
            let proven = base_red
                .iter()
                .filter(|record| record.retains_failure_evidence())
                .collect::<Vec<_>>();
            assert_eq!(
                proven
                    .iter()
                    .map(|record| record.failing_check_names())
                    .collect::<Vec<_>>(),
                [vec!["test"]],
                "{case}: the unchanged proof is retained once: {base_red:?}"
            );
            assert!(
                polls >= 5,
                "{case}: the sibling poll was repeated ({polls})"
            );
            for check in proven[0].checks.as_ref().unwrap() {
                assert_ne!(
                    check["failed_job"]["name"], "lint",
                    "{case}: a passing sibling is no failed job: {check}"
                );
            }
        } else if case == "pending_tip_new_signature" {
            // The same failed head, landed base and job names are read again
            // with another normalized signature and no new Git commit: both
            // signed proofs reach durable history, each once.
            let proven = base_red
                .iter()
                .filter(|record| record.retains_failure_evidence())
                .collect::<Vec<_>>();
            let signatures = proven
                .iter()
                .map(|record| {
                    assert_eq!(record.failing_check_names(), ["lint", "test"], "{case}");
                    assert_eq!(record.failed_head, fx.candidate, "{case}");
                    assert_eq!(record.landed_base.as_deref(), Some(tip.as_str()), "{case}");
                    record
                        .checks
                        .as_ref()
                        .unwrap()
                        .iter()
                        .map(|check| {
                            assert_eq!(check["base_commit"], tip.as_str(), "{case}: {check}");
                            check["signature"].as_str().unwrap().to_owned()
                        })
                        .collect::<Vec<_>>()
                })
                .collect::<Vec<_>>();
            assert_eq!(
                signatures.len(),
                2,
                "{case}: one record per proof: {base_red:?}"
            );
            assert!(
                signatures[0]
                    .iter()
                    .all(|text| text.contains("broken_base")),
                "{case}: {signatures:?}"
            );
            assert!(
                signatures[1].iter().all(|text| text.contains("reran_base")),
                "{case}: {signatures:?}"
            );
            assert!(polls >= 6, "{case}: the new proof was repeated ({polls})");
        } else if case == "pending_tip_stays_red" {
            // The pending observation may write one minimal hold; the proven
            // matching failure on the same base must still write its evidence,
            // once, however many polls repeat it.
            let proven = base_red
                .iter()
                .filter(|record| record.retains_failure_evidence())
                .collect::<Vec<_>>();
            assert_eq!(proven.len(), 1, "{case}: one proven hold: {base_red:?}");
            assert!(
                base_red.len() <= 2,
                "{case}: repeated polls add no hold: {base_red:?}"
            );
            assert!(polls >= 3, "{case}: repeated polls retain the hold");
            // Shared-base admission proves a circular wait only from a
            // known-red record naming the checks, signature and base commit.
            let record = proven[0];
            assert_eq!(record.path.as_deref(), Some("known_red_base"), "{case}");
            assert_eq!(record.landed_base.as_deref(), Some(tip.as_str()), "{case}");
            assert_eq!(record.failing_check_names(), ["lint", "test"], "{case}");
            for check in record.checks.as_ref().unwrap() {
                assert_eq!(check["base_commit"], tip.as_str(), "{case}: {check}");
                assert!(
                    check["signature"]
                        .as_str()
                        .is_some_and(|text| text.contains("broken_base")),
                    "{case}: the matching signature is retained: {check}"
                );
            }
        } else if case == "skipped_tip_red_parent" {
            assert!(
                base_red
                    .iter()
                    .any(|record| record.path.as_deref() == Some("known_red_base")
                        && record.checks.as_ref().unwrap()[0]["base_commit"]
                            == fork_point.as_str()),
                "{case}: the newest red commit decides: {base_red:?}"
            );
        } else {
            assert!(
                error.contains("did not run to a result") && polls >= 2,
                "{case}: held across polls ({polls}): {error}"
            );
        }
        assert_eq!(fx.remote_tip(BRANCH), fx.candidate, "{case}");
    }
    assert_no_merge_or_landing(&fx, &host, TaskStatus::Review, case);
}

#[test]
fn failed_check_base_refresh_refuses_before_publication() {
    auto_fix_table(
        "auto_fix::failed_check_base_refresh_refuses_before_publication",
        "validation_failed base_moved merge_moved validation_moved candidate_moved",
        |case, row| {
            let (fx, host) = opened_review(row);
            let shared = "error[E0433]: cannot find module `broken_base`\n";
            plant_shared_base_failure(&fx, shared);
            let tip = land_on_base(&fx, "fix the base");
            plant_commit_ci(&fx, &tip, 31, "success", "");
            fx.script_checks(&["failure"]);
            let mut input = waited_auto_fix_input(&fx, 30, Some(5));
            input["base_sync"] = json!("remote");

            let expected_error = if case == "candidate_moved" {
                let repo = fx.repo.clone();
                *host.before_validation.lock().unwrap() = Some(Box::new(move || {
                    git(&repo, &["commit", "--allow-empty", "-m", "after refresh"]);
                }));
                host.require_commands(&[&format!(
                    "touch '{}/validation-started'",
                    fx.forge.display()
                )]);
                "repair candidate moved"
            } else if case != "validation_failed" {
                // Move the remote only after Git returns the diagnosed SHA
                // for the completion preflight, before publication can start.
                let remote = fx.forge.join("remote.git");
                let tree = git(&fx.repo, &["rev-parse", &format!("{tip}^{{tree}}")]);
                let next = git(
                    &remote,
                    &[
                        "-c",
                        "user.name=Orbit Test",
                        "-c",
                        "user.email=orbit@example.invalid",
                        "commit-tree",
                        &tree,
                        "-p",
                        &tip,
                        "-m",
                        "unexamined base",
                    ],
                );
                git(&fx.repo, &["fetch", remote.to_str().unwrap(), &next]);
                let real_git = std::env::split_paths(&std::env::var_os("PATH").unwrap())
                    .map(|dir| dir.join("git"))
                    .find(|path| path.is_file())
                    .unwrap();
                let wrapper = row.join("bin/git");
                let stage = match case {
                    "merge_moved" => "merge",
                    "validation_moved" => "validation",
                    _ => "publish",
                };
                fs::write(
                    &wrapper,
                    format!(
                        "#!/bin/sh\nset -eu\n\
                         case \"$*\" in\n\
                         *' rev-parse --verify refs/remotes/origin/{BASE}^{{commit}}')\n\
                         if [ -f '{forge}/base-reserved' ]; then\n\
                           if [ ! -f '{forge}/resolved' ]; then\n\
                             touch '{forge}/resolved'\n\
                           elif [ ! -f '{forge}/preflight' ]; then\n\
                             touch '{forge}/preflight'\n\
                             if [ '{stage}' = merge ]; then\n\
                               '{real_git}' update-ref refs/remotes/origin/{BASE} '{next}' '{tip}'\n\
                             fi\n\
                           elif [ ! -f '{forge}/base-moved' ]; then\n\
                             if [ '{stage}' = validation ]; then\n\
                               '{real_git}' update-ref refs/remotes/origin/{BASE} '{next}' '{tip}'\n\
                             elif [ '{stage}' = publish ]; then\n\
                               '{real_git}' \"$@\"\n\
                               '{real_git}' --git-dir='{remote}' update-ref refs/heads/{BASE} '{next}' '{tip}'\n\
                               touch '{forge}/base-moved'\n\
                               exit 0\n\
                             fi\n\
                             touch '{forge}/base-moved'\n\
                           fi\n\
                         fi ;;\n\
                         esac\n\
                         exec '{real_git}' \"$@\"\n",
                        real_git = real_git.display(),
                        forge = fx.forge.display(),
                        remote = remote.display(),
                    ),
                )
                .unwrap();
                fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();
                "the base advanced"
            } else {
                host.require_commands(&[&format!(
                    "if test -f base.txt && test -f {FEATURE}; then exit 23; fi"
                )]);
                "23"
            };

            let error = if matches!(case, "validation_failed" | "candidate_moved") {
                super::complete_with_logical_clock(&host, &input)
                    .expect_err(case)
                    .to_string()
            } else {
                let unexpected = ["unexpected_step", "unexpected_final", "unexpected_failure"];
                arm_unexpected_actions(&host, &unexpected);
                let mut job = job_asset(json!([{
                    "id": "complete", "target": "activity:pr_complete",
                    "recovery_activity": "unexpected_step", "default_input": input,
                }]));
                job.final_recovery_activity = Some("unexpected_final".into());
                job.failure_activity = Some("unexpected_failure".into());
                let error = run_job(
                    &host,
                    job,
                    &[
                        ("pr_complete", "pr_complete"),
                        ("unexpected_step", "unexpected_step"),
                        ("unexpected_final", "unexpected_final"),
                        ("unexpected_failure", "unexpected_failure"),
                    ],
                    RUN_ID,
                    json!({}),
                    None,
                )
                .expect_err(case);
                let refusal = DeliveryRefusal::BaseChaseExhausted;
                assert!(
                    matches!(
                        &error,
                        DispatchError::DeliveryRefused { refusal: actual, .. } if *actual == refusal
                    ),
                    "{case}: {error}"
                );
                assert_eq!(
                    orbit_types::workflow::HeldFailure::of(
                        Some(error.failure_code()),
                        Some(&error.to_string())
                    ),
                    Some(orbit_types::workflow::HeldFailure::DeliveryRefused(refusal))
                );
                assert_no_unexpected_ran(&host, &unexpected, case);
                assert!(repair_attempts(&host).is_empty(), "{case}");
                error.to_string()
            };
            if case == "base_moved" {
                assert_ne!(fx.remote_tip(BASE), tip);
            }
            if case == "candidate_moved" {
                assert!(error.contains("auto_fix_stopped:"), "{error}");
                assert!(!fx.forge.join("validation-started").exists());
                assert_no_validation_evidence(&host, case);
            }
            assert_eq!(fx.remote_tip(BRANCH), fx.candidate, "{case}: {error}");
            assert!(error.contains(expected_error), "{case}: {error}");
            if case == "merge_moved" {
                assert_eq!(fx.head(), fx.candidate, "merge must not start");
            } else if case != "validation_failed" {
                assert_ne!(fx.head(), fx.candidate, "local refresh must be merged");
            }
            assert_eq!(fx.forge_state("merged"), None, "{case}");
            if case == "validation_failed" {
                assert_validated_head(&host, &fx.head(), case);
                // A prior source-repair admission cannot publish the local
                // merge on retry, even if validation policy now allows it.
                seed_attempt(
                    &host,
                    &fx.candidate,
                    PrAutoFixBlocker::FailedChecks,
                    1,
                    RUN_ID,
                );
                host.require_commands(&[]);
                let error = super::complete_with_logical_clock(&host, &input)
                    .expect_err("retry must refuse the unpublished merge")
                    .to_string();
                assert!(error.contains("already reserved"), "{error}");
                assert_eq!(fx.remote_tip(BRANCH), fx.candidate, "{case}: retry");
            }
            assert!(repair_pushes(&host).is_empty());
            assert_no_merge_or_landing(&fx, &host, TaskStatus::Review, case);
        },
    );
}

/// A conflict remains held while the shared failure is red, then follows the
/// ordinary conflict recovery after the current base proves green.
#[test]
fn held_conflict_recovers_after_base_turns_green() {
    auto_fix_table(
        "auto_fix::held_conflict_recovers_after_base_turns_green",
        "reported_conflict refresh_conflict",
        |case, row| {
            let (fx, host, tip) = conflicting_red_base(row);
            let shared = "error[E0433]: cannot find module `broken_base`\n";
            plant_commit_ci(&fx, &tip, 31, "failure", shared);
            stage_commit_jobs(
                &fx,
                &tip,
                fx.status_reads() + 3,
                Some(&[("test", "success")]),
            );
            fx.script_checks(&[if case == "reported_conflict" {
                "dirty_failure"
            } else {
                "failure"
            }]);
            let input = waited_auto_fix_input(&fx, 30, Some(5));
            let conflict = completion_conflict(super::complete_with_logical_clock(&host, &input));
            assert_eq!(conflict.target_base_sha, tip);
            assert_eq!(conflict.conflicting_paths, vec![FEATURE.to_string()]);
            assert_eq!(
                host.history(TASK_ID)
                    .iter()
                    .filter(|e| e.event == PR_AUTO_FIX_BASE_RED_EVENT)
                    .count(),
                1
            );
            if case == "reported_conflict" {
                let history = host.history(TASK_ID);
                let entry = history
                    .iter()
                    .find(|entry| entry.event == PR_AUTO_FIX_BASE_RED_EVENT)
                    .unwrap();
                let record = PrAutoFixBaseRed::from_entry(entry).unwrap();
                assert_eq!(
                    entry.decision,
                    Some(TaskDecision::PrAutoFixBaseRed(record.clone()))
                );
                assert_eq!(record.failed_head, fx.candidate);
                assert_eq!(record.path.as_deref(), Some("known_red_base"));
                assert_eq!(record.landed_base.as_deref(), Some(tip.as_str()));
                assert_eq!(record.failing_check_names(), ["test"]);
                let checks = record.checks.as_ref().unwrap();
                assert_eq!(checks.len(), 1);
                assert_eq!(checks[0]["base_commit"], tip);
                assert_eq!(
                    checks[0]["signature"],
                    "error[e0433]: cannot find module `broken_base`"
                );
                assert!(
                    !history
                        .iter()
                        .any(|entry| PrAutoFixHeadFailure::from_entry(entry).is_some())
                );
            }
            assert_eq!(repair_attempts(&host).len(), 1);
            assert_eq!(
                repair_attempts(&host)[0].blocker,
                PrAutoFixBlocker::Conflict
            );
            let recovered = recover_completion(&fx, &host, &conflict, "resolved\n");
            let mut checks = vec!["dirty"; fx.status_reads()];
            checks.extend(["dirty", "success"]);
            fx.script_checks(&checks);
            let output = super::complete_with_logical_clock(&host, &input)
                .expect("recovered conflict is published");
            assert_eq!(fx.remote_tip(BRANCH), recovered);
            assert_eq!(output["merge"]["head_sha"], recovered);
        },
    );
}

/// A conflict with no decisive base result must not acquire a proven hold.
#[test]
fn conflicting_pending_base_has_no_proven_red_hold() {
    auto_fix_table(
        "auto_fix::conflicting_pending_base_has_no_proven_red_hold",
        "pending inconclusive",
        |case, row| {
            let (fx, host, tip) = conflicting_red_base(row);
            if case == "pending" {
                plant_commit_ci(&fx, &tip, 31, "", "");
            }
            fx.script_checks(&["dirty_failure"]);
            let input = waited_auto_fix_input(&fx, 10, Some(5));
            let _ = super::complete_with_logical_clock(&host, &input);
            assert!(
                host.history(TASK_ID)
                    .iter()
                    .filter_map(PrAutoFixBaseRed::from_entry)
                    .all(|record| record.path.as_deref() != Some("known_red_base")),
                "{case}"
            );
        },
    );
}

/// Plants a candidate whose `CI / test` failed on run 11, attempt 1, beside a
/// passing older base run: the state an untouched-path failure holds on.
fn docs_pr_with_older_green_base(row: &std::path::Path) -> (Fixture, DeliveryHost) {
    let (fx, host) = docs_only_pr(row);
    let log = "error: source failure\n --> src/contract:1:1\n";
    plant_head_and_base_ci(&fx, log, ("success", "passed"));
    for (sha, start, end, conclusion) in [
        (&fx.candidate, "05:00:00", "05:01:00", "failure"),
        (&fx.base_sha, "04:58:00", "04:59:00", "success"),
    ] {
        let dir = fx.forge.join("commit-ci").join(sha);
        let mut jobs = jobs_listing(
            if sha == &fx.candidate { 11 } else { 21 },
            &[("test", conclusion)],
        );
        jobs["jobs"][0]["started_at"] = json!(format!("2026-10-27T{start}Z"));
        jobs["jobs"][0]["completed_at"] = json!(format!("2026-10-27T{end}Z"));
        fs::write(dir.join("jobs.json"), serde_json::to_vec(&jobs).unwrap()).unwrap();
        let mut runs: Value =
            serde_json::from_slice(&fs::read(dir.join("runs.json")).unwrap()).unwrap();
        runs["workflow_runs"][0]["status"] = json!("completed");
        runs["workflow_runs"][0]["conclusion"] = json!(conclusion);
        runs["workflow_runs"][0]["run_attempt"] = json!(1);
        runs["workflow_runs"][0]["run_started_at"] = json!(format!("2026-10-27T{start}Z"));
        if sha == &fx.candidate {
            runs["workflow_runs"][0]["event"] = json!("pull_request");
            runs["workflow_runs"][0]["pull_requests"] = json!([{"number": 42}]);
        }
        fs::write(dir.join("runs.json"), serde_json::to_vec(&runs).unwrap()).unwrap();
        if sha == &fx.base_sha {
            fx.write_forge("base-push-runs.json", runs.to_string());
        }
    }
    fx.script_checks(&["failure"]);
    (fx, host)
}

/// Reproduce the hosted API capture overflow with 100 ordinary run/job rows.
/// Long commit messages and step metadata are unused by classification. The
/// decisive newest run and same-check job are last, beyond a smaller first page.
fn plant_oversized_base_ci(fx: &Fixture, collection: &str) {
    let dir = fx.forge.join("commit-ci").join(&fx.base_sha);
    let mut runs: Value =
        serde_json::from_slice(&fs::read(dir.join("runs.json")).unwrap()).unwrap();
    let run_id = 1021;
    let mut latest = runs["workflow_runs"][0].clone();
    latest["id"] = json!(run_id);
    latest["head_commit"] = json!({
        "id": fx.base_sha,
        "message": "Describe the source change and its validation.\n".repeat(400),
        "author": {"name":"Contributor", "email":"contributor@example.invalid"}
    });
    runs["workflow_runs"][0] = latest.clone();
    fs::write(dir.join("runs.json"), runs.to_string()).unwrap();
    fs::write(dir.join("run_id"), run_id.to_string()).unwrap();
    let mut history = (1..100)
        .map(|id| {
            let mut older = latest.clone();
            older["id"] = json!(id);
            older
        })
        .collect::<Vec<_>>();
    history.push(latest);
    let response = json!({"total_count":100,"workflow_runs":history}).to_string();
    assert!(
        response.len() > 1024 * 1024,
        "raw workflow response exceeds the default process cap"
    );
    if collection == "runs" {
        fx.write_forge("base-push-runs.json", response);
    } else {
        fx.write_forge("base-push-runs.json", runs.to_string());
    }

    let mut jobs = jobs_listing(run_id, &[("test", "success")]);
    let mut decisive = jobs["jobs"][0].clone();
    decisive["steps"] = json!(
        (0..80)
            .map(|number| json!({
                "name":format!("Build phase {number}"), "number":number,
                "status":"completed", "conclusion":"success",
                "started_at":"2026-10-27T04:58:00Z", "completed_at":"2026-10-27T04:59:00Z"
            }))
            .collect::<Vec<_>>()
    );
    decisive["started_at"] = json!("2026-10-27T04:58:00Z");
    decisive["completed_at"] = json!("2026-10-27T04:59:00Z");
    let mut listed = (1..100)
        .map(|index| {
            let mut other = decisive.clone();
            other["id"] = json!(run_id + 1 + index);
            other["name"] = json!(format!("matrix sibling {index}"));
            other
        })
        .collect::<Vec<_>>();
    listed.push(decisive);
    jobs["jobs"] = json!(listed);
    jobs["total_count"] = json!(100);
    let response = jobs.to_string();
    assert!(
        response.len() > 1024 * 1024,
        "raw job response exceeds the default process cap"
    );
    if collection == "jobs" {
        fs::write(dir.join("jobs.json"), response).unwrap();
    }
}

/// Invalid projected base evidence stays an adapter error. It cannot establish
/// a known-red base or suppress a repair whose own source evidence is complete.
#[test]
fn auto_fix_repairs_without_treating_unreadable_base_as_known_red() {
    auto_fix_table(
        "auto_fix::auto_fix_repairs_without_treating_unreadable_base_as_known_red",
        "missing_runs malformed_runs incomplete_runs unreadable_jobs incomplete_jobs object_jobs",
        |case, row| {
            let (fx, host) = docs_pr_with_older_green_base(row);
            let dir = fx.forge.join("commit-ci").join(&fx.base_sha);
            match case {
                "missing_runs" => fx.write_forge("base-push-runs.json", "{\"total_count\":1}"),
                "malformed_runs" => {
                    let runs: Value =
                        serde_json::from_slice(&fs::read(dir.join("runs.json")).unwrap()).unwrap();
                    fx.write_forge(
                        "base-push-runs.json",
                        json!({
                            "total_count":1, "workflow_runs":{"run":runs["workflow_runs"][0]}
                        })
                        .to_string(),
                    );
                }
                "incomplete_runs" => {
                    let mut runs: Value =
                        serde_json::from_slice(&fs::read(dir.join("runs.json")).unwrap()).unwrap();
                    runs["total_count"] = json!(2);
                    fs::write(dir.join("runs.json"), runs.to_string()).unwrap();
                    // Exact-tip evidence requires a complete listing. The ancestry
                    // window deliberately remains bounded and may have a larger count.
                    let error = host.run_private_vcs_operation("ci.commit_jobs", json!({
                        "workspace_path":fx.repo, "commit":fx.base_sha, "latest_push_branch":BASE
                    })).unwrap_err();
                    assert!(
                        error.to_string().contains("base push runs were incomplete"),
                        "{error}"
                    );
                }
                "unreadable_jobs" => fs::write(dir.join("jobs.json"), "unreadable").unwrap(),
                "incomplete_jobs" | "object_jobs" => {
                    let mut jobs = jobs_listing(21, &[("test", "success")]);
                    if case == "object_jobs" {
                        jobs["jobs"] = json!({"job":jobs["jobs"][0]});
                    } else {
                        jobs["total_count"] = json!(2);
                    }
                    fs::write(dir.join("jobs.json"), jobs.to_string()).unwrap();
                }
                _ => unreachable!(),
            }
            if case != "incomplete_runs" {
                let read = host.run_private_vcs_operation(
                    "ci.commit_jobs",
                    json!({
                        "workspace_path":fx.repo, "commit":fx.base_sha,
                        "latest_push_branch":BASE, "base_push_tip":fx.base_sha
                    }),
                );
                assert!(
                    read.is_err(),
                    "{case}: invalid evidence must not become a passing base: {read:?}"
                );
            }
            let error = action(&host, "pr_complete", &auto_fix_input(&fx)).unwrap_err();
            assert!(is_check_repair(&error.to_string()), "{case}: {error}");
            assert_eq!(
                repair_attempts(&host).len(),
                1,
                "{case}: complete head evidence admits repair"
            );
            assert!(
                !host
                    .history(TASK_ID)
                    .iter()
                    .any(|entry| entry.event == "pr_auto_fix_base_red")
            );
            assert_nothing_landed(&fx, &host, TaskStatus::Review, case);
        },
    );
}

/// Auto-fix admits source repair on an older green base without a repeat.
/// This job declares no `step_failure_recovery`, so that in-budget handoff
/// holds the run in review and does not enter final recovery. Independent
/// final recovery still requires the same-PR later attempt when auto-fix is
/// off. Oversized workflow and job payloads exercise the normal 1 MiB process
/// capture bound without gating auto-fix. The refused-history row is
/// the former `held_first_failure_survives_a_refused_history_write` scenario:
/// a refused first-failure record still holds and dispatches no recovery.
#[test]
fn older_green_base_holds_recovery_until_matching_pr_rerun() {
    isolated(
        "auto_fix::older_green_base_holds_recovery_until_matching_pr_rerun",
        |sandbox| {
            for (auto_fix, oversized, refused) in [
                (false, "", false),
                (true, "", false),
                (true, "runs", false),
                (true, "jobs", false),
                (false, "", true),
            ] {
                in_fresh_row(sandbox, |row| {
                    let (fx, host) = docs_pr_with_older_green_base(row);
                    if refused {
                        *locked(&host.fail_history_events) = vec!["ci_base_suspect".into()];
                    }
                    if !oversized.is_empty() {
                        plant_oversized_base_ci(&fx, oversized);
                    }
                    let detail = if refused {
                        "refused_history_write".to_string()
                    } else {
                        format!("auto_fix={auto_fix} oversized={oversized}")
                    };
                    let context = host.task(TASK_ID).context_files;
                    script_workspace_checkpoint(&fx, &host);
                    host.script("unexpected_step", json!({}));
                    host.script("test_final_decision", json!({"decision":"escalate", "diagnosis":"repeated source failure", "human_action":"repair"}));
                    let mut input = waited_auto_fix_input(&fx, 15, None);
                    input["auto_fix"] = json!(auto_fix);
                    let activities = green_base_hold_activities();
                    let result = run_job(
                        &host,
                        completion_with_final_recovery(&input, true),
                        &activities,
                        RUN_ID,
                        json!({"task_ids":[TASK_ID]}),
                        None,
                    );
                    assert!(
                        !matches!(&result, Ok(outcome) if outcome.success),
                        "{detail}"
                    );
                    if auto_fix {
                        let error = result.expect_err(
                            "{detail}: an absent check-repair activity holds the source repair",
                        );
                        assert_eq!(
                            error.failure_code(),
                            "delivery_check_repair_activity_absent",
                            "{detail}: {error}"
                        );
                        match &error {
                            DispatchError::DeliveryRefused {
                                refusal, message, ..
                            } => {
                                assert_eq!(
                                    *refusal,
                                    DeliveryRefusal::CheckRepairActivityAbsent,
                                    "{detail}: {message}"
                                );
                                assert!(
                                    is_check_repair(message),
                                    "{detail}: the hold keeps the admitted source repair: {message}"
                                );
                            }
                            other => panic!("{detail}: expected a typed hold, got {other}"),
                        }
                        assert!(
                            !scripted_ran(&host, "test_final_decision"),
                            "{detail}: the hold does not enter final recovery"
                        );
                        assert_eq!(repair_attempts(&host).len(), 1, "{detail}");
                        assert!(
                            !host.history(TASK_ID).iter().any(|entry| matches!(
                                entry.event.as_str(),
                                "pr_auto_fix_base_red"
                            )),
                            "{detail}: suspicion does not gate repair"
                        );
                        assert_no_context_widening(&host, &context, &detail);
                        assert_nothing_landed(&fx, &host, TaskStatus::Review, &detail);
                        return;
                    }
                    assert!(
                        !scripted_ran(&host, "test_final_decision"),
                        "{detail}: an older green base alone cannot dispatch final recovery: {result:?}"
                    );
                    assert!(
                        !scripted_ran(&host, "unexpected_step"),
                        "{detail}: no step recovery"
                    );
                    assert!(repair_attempts(&host).is_empty(), "{detail}");
                    if !refused {
                        // The held first failure is retained without any
                        // pre-seeded rerun record, so the repeated failure
                        // below can be matched against it.
                        let suspects: Vec<Value> = host
                            .history(TASK_ID)
                            .iter()
                            .filter(|entry| entry.event == "ci_base_suspect")
                            .filter_map(|entry| serde_json::from_str(entry.note.as_deref()?).ok())
                            .collect();
                        assert!(
                            suspects.iter().any(|note| note["head"] == fx.candidate
                                && note["run_id"] == 11
                                && note["run_attempt"] == 1
                                && note["check"] == "CI / test"
                                && note["signature"] == "error: source failure"),
                            "{detail}: first failure is recorded: {suspects:?}"
                        );
                        assert!(
                            !host
                                .history(TASK_ID)
                                .iter()
                                .any(|entry| entry.event == CI_CHECK_RERUN_EVENT),
                            "{detail}: no rerun record is pre-seeded"
                        );
                    }
                    assert_no_context_widening(&host, &context, &detail);
                    assert_nothing_landed(
                        &fx,
                        &host,
                        if auto_fix {
                            TaskStatus::Review
                        } else {
                            TaskStatus::Backlog
                        },
                        &detail,
                    );
                    if refused {
                        return;
                    }

                    // The same unchanged head now repeats the failure the
                    // first attempt recorded above. Final recovery observes
                    // it independently, with auto-fix off and no pre-seeded
                    // `ci_check_rerun` or `ci_base_suspect` history.
                    host.set_status(TASK_ID, TaskStatus::Review);
                    let dir = fx.forge.join("commit-ci").join(&fx.candidate);
                    let mut jobs = jobs_listing(12, &[("test", "failure")]);
                    jobs["jobs"][0]["started_at"] = json!("2026-10-27T05:02:00Z");
                    jobs["jobs"][0]["completed_at"] = json!("2026-10-27T05:03:00Z");
                    fs::write(dir.join("jobs.json"), serde_json::to_vec(&jobs).unwrap()).unwrap();
                    let mut runs: Value =
                        serde_json::from_slice(&fs::read(dir.join("runs.json")).unwrap()).unwrap();
                    runs["workflow_runs"][0]["run_attempt"] = json!(2);
                    runs["workflow_runs"][0]["run_started_at"] = json!("2026-10-27T05:02:00Z");
                    fs::write(dir.join("runs.json"), serde_json::to_vec(&runs).unwrap()).unwrap();
                    let mut input = input;
                    input["auto_fix"] = json!(false);
                    let job = completion_with_final_recovery(&input, false);
                    let result = run_job(
                        &host,
                        job,
                        &activities,
                        "jrun-matching-rerun",
                        json!({"task_ids":[TASK_ID]}),
                        None,
                    );
                    assert!(!matches!(&result, Ok(outcome) if outcome.success));
                    assert!(
                        scripted_ran(&host, "test_final_decision"),
                        "{detail}: same-signature rerun admits final recovery: {result:?}"
                    );
                });
            }
        },
    );
}

/// A second required failure must reach both repair admission and the job's
/// independent final-recovery observation, even when the earlier error is stale.
#[test]
fn auto_fix_settles_staggered_required_failures_before_repair_and_final_recovery() {
    auto_fix_table(
        "auto_fix::auto_fix_settles_staggered_required_failures_before_repair_and_final_recovery",
        "settled timeout policy_ahead",
        |case, row| {
            let (fx, host) = opened_review(row);
            plant_paired_commit_ci(
                &fx,
                &fx.candidate,
                11,
                &[("test", "failure"), ("lint", "failure")],
                "unused",
            );
            let logs = fx.forge.join("commit-ci").join(&fx.candidate);
            fs::write(logs.join("log-12"), "error: candidate compile failure\n").unwrap();
            fs::write(logs.join("log-13"), "error: candidate lint failure\n").unwrap();
            plant_commit_ci(&fx, &fx.base_sha, 21, "success", "passed");
            fx.script_checks(if case == "settled" {
                &["paired_pending", "paired_pending", "paired_failure"]
            } else {
                &["paired_pending"]
            });
            if case == "policy_ahead" {
                // The sibling concludes between the rollup and policy
                // reads; its newer failure must join repair evidence.
                fs::write(fx.forge.join("required-policy"), serde_json::to_vec(&json!({
                    "data":{"repository":{"pullRequest":{"headRefOid":fx.candidate,
                        "commits":{"nodes":[{"commit":{"oid":fx.candidate,
                            "statusCheckRollup":{"contexts":{"pageInfo":{"hasNextPage":false},"nodes":[
                                {"name":"test","isRequired":true,"status":"COMPLETED","conclusion":"FAILURE"},
                                {"name":"lint","isRequired":true,"status":"COMPLETED","conclusion":"FAILURE"}
                            ]}}
                        }}]}}
                    }}
                })).unwrap()).unwrap();
            }
            let input = waited_auto_fix_input(&fx, 15, None);
            let error = super::complete_with_logical_clock(&host, &input)
                .expect_err("failed checks cannot complete")
                .to_string();
            let attempts = repair_attempts(&host);
            assert_eq!(
                fx.status_reads(),
                if case == "policy_ahead" { 1 } else { 3 },
                "repair requires settled policy: {error}"
            );
            if case != "timeout" {
                assert_eq!(attempts.len(), 1);
                for diagnostic in ["candidate compile failure", "candidate lint failure"] {
                    assert!(
                        error.contains(diagnostic),
                        "both signatures reach repair: {error}"
                    );
                }
                for name in ["CI / test", "CI / lint"] {
                    assert!(error.contains(name), "both jobs reach repair: {error}");
                }
            } else {
                assert!(attempts.is_empty(), "timeout spends no repair attempt");
                assert!(error.contains("timed out"), "{error}");
            }

            // A fresh admission exercises final recovery's independent
            // observation of both failures. Reusing the earlier ledger
            // is now a typed repair-dispatched hold and cannot recover.
            // The budget is spent, so the settled failures fail on the
            // ordinary path to final recovery instead of holding as an
            // admitted check repair [ORB-23232].
            let host = DeliveryHost::new(&fx.repo, TaskStatus::Review);
            host.publish_pr(TASK_ID);
            seed_spent(&host, 1, PrAutoFixBlocker::FailedChecks, RUN_ID);
            script_workspace_checkpoint(&fx, &host);
            host.script(
                "test_final_decision",
                json!({"decision":"escalate",
                "diagnosis":"inspect both failures", "human_action":"repair"}),
            );
            let job = completion_with_final_recovery(&input, false);
            let outcome = run_job(
                &host,
                job,
                &[
                    ("checkpoint", "test_checkpoint"),
                    ("pr_complete", "pr_complete"),
                    ("decide", "test_final_decision"),
                ],
                RUN_ID,
                json!({"task_ids": [TASK_ID]}),
                None,
            );
            assert!(!matches!(&outcome, Ok(outcome) if outcome.success));
            let recovery = host
                .scripted_inputs
                .lock()
                .unwrap()
                .get("test_final_decision")
                .cloned();
            if case != "timeout" {
                let recovery = recovery.expect("settled checks authorize a complete diagnosis");
                let activity = load_activity_asset(
                    &fs::read_to_string(
                        workspace_root()
                            .join("crates/orbit-core/assets/activities/final_recovery.yaml"),
                    )
                    .unwrap(),
                )
                .unwrap();
                let schema = jsonschema::draft7::new(&activity.spec.input_schema_json).unwrap();
                // The deterministic stand-in adds its dispatch step id;
                // an agent activity receives the original envelope.
                let mut agent_input = recovery.clone();
                agent_input.as_object_mut().unwrap().remove("step_id");
                let errors = schema
                    .iter_errors(&agent_input)
                    .map(|error| error.to_string())
                    .collect::<Vec<_>>();
                assert!(errors.is_empty(), "canonical recovery input: {errors:?}");
                let evidence = &recovery["required_check_failures"];
                assert_eq!(evidence["head_sha"], fx.candidate);
                let failures = evidence["failed_checks"].as_array().unwrap();
                assert_eq!(failures.len(), 2);
                for (name, signature) in [
                    ("test", "candidate compile failure"),
                    ("lint", "candidate lint failure"),
                ] {
                    let failure = failures.iter().find(|entry| entry["name"] == name).unwrap();
                    assert!(failure["evidence"].as_str().unwrap().contains(signature));
                }
            } else {
                assert!(
                    recovery.is_none(),
                    "partial checks cannot authorize a base-only diagnosis"
                );
                // The merge-wait budget expiry is now a typed hold:
                // final recovery does not run and the task stays in review.
                let error = outcome.expect_err("the timeout case holds");
                assert!(
                    matches!(
                        &error,
                        DispatchError::DeliveryRefused {
                            refusal: DeliveryRefusal::CompletionBudgetExpired,
                            ..
                        }
                    ),
                    "{case}: pending checks park as a held budget expiry: {error}"
                );
                assert_eq!(host.status(TASK_ID), TaskStatus::Review);
            }
            assert_eq!(fx.head(), fx.candidate);
            assert_nothing_landed(&fx, &host, TaskStatus::Review, case);
        },
    );
}

/// A different run's dispatched repair and an unreadable log without an exact
/// provider attempt both hold completion without dispatching recovery or a rerun.
/// The rows cover dispatched repair and missing attempt evidence.
#[test]
fn auto_fix_holds_typed_refusals_without_dispatching_recovery() {
    auto_fix_table(
        "auto_fix::auto_fix_holds_typed_refusals_without_dispatching_recovery",
        "dispatched_repair unreadable_log",
        |case, row| {
            if case == "dispatched_repair" {
                dispatched_repair_hold(row, case);
            } else {
                unreadable_log_hold(row, case);
            }
        },
    );
}

/// A different run already dispatched the conflict repair for this exact head.
/// The public job must preserve a typed hold and skip every recovery/handoff.
fn dispatched_repair_hold(row: &std::path::Path, case: &str) {
    let (fx, host) = opened_review(row);
    fx.script_checks(&["dirty"]);
    seed_attempt(
        &host,
        &fx.candidate,
        PrAutoFixBlocker::Conflict,
        1,
        "earlier-run",
    );
    let unexpected = [
        "unexpected_recovery",
        "unexpected_failure",
        "unexpected_final_recovery",
    ];
    arm_unexpected_actions(&host, &unexpected);
    let input = auto_fix_input(&fx);
    let mut job = job_asset(json!([{
        "id": "complete", "target": "activity:pr_complete",
        "recovery_activity": "unexpected_recovery", "default_input": input,
    }]));
    job.failure_activity = Some("unexpected_failure".into());
    job.final_recovery_activity = Some("unexpected_final_recovery".into());
    let error = run_job(
        &host,
        job,
        &[
            ("pr_complete", "pr_complete"),
            ("unexpected_recovery", "unexpected_recovery"),
            ("unexpected_failure", "unexpected_failure"),
            ("unexpected_final_recovery", "unexpected_final_recovery"),
        ],
        RUN_ID,
        json!({}),
        None,
    )
    .unwrap_err();
    let refusal = DeliveryRefusal::RepairDispatched;
    assert!(
        matches!(&error, DispatchError::DeliveryRefused { refusal: actual, .. } if *actual == refusal),
        "{case}: {error}"
    );
    assert_eq!(error.failure_code(), refusal.error_code());
    assert_eq!(
        orbit_types::workflow::HeldFailure::of(
            Some(error.failure_code()),
            Some(&error.to_string())
        ),
        Some(orbit_types::workflow::HeldFailure::DeliveryRefused(refusal))
    );
    assert_eq!(repair_attempts(&host).len(), 1);
    assert_nothing_landed(&fx, &host, TaskStatus::Review, case);
    assert!(host.failure_checkpoints().is_empty());
    assert_no_unexpected_ran(&host, &unexpected, case);
}

/// An unreadable check log with no provider attempt identity keeps its inconclusive hold.
fn unreadable_log_hold(row: &std::path::Path, case: &str) {
    let (fx, host) = failed_checks_without_prerequisite(row);
    host.script(
        "ci.job_log",
        json!({"log": "partial", "truncated": true, "source_complete": false, "source": "run_log"}),
    );
    let error = action(&host, "pr_complete", &auto_fix_input(&fx)).expect_err(case);
    let refusal = DeliveryRefusal::CheckEvidenceInconclusive;
    assert_refusal(&error, refusal, case);
    assert!(
        error.to_string().contains("auto_fix_stopped"),
        "{case}: {error}"
    );
    assert!(
        error.to_string().contains("could not be read"),
        "{case}: {error}"
    );
    assert!(repair_attempts(&host).is_empty());
    assert!(
        !host
            .history(TASK_ID)
            .iter()
            .any(|entry| { entry.event == orbit_types::workflow::CI_RERUN_RESERVED_EVENT }),
        "{case}: an unreadable log with no attempt identity grants no rerun"
    );
    assert_no_merge_or_landing(&fx, &host, TaskStatus::Review, case);
}

/// [ORB-28485] Repair admission reads the required checks again after the
/// base-tip comparison settled. When that later read finds a required check
/// unconcluded, or names another head, the stop is a typed hold the next
/// auto-fix pass can retry: no repair agent runs, the pull request stays open
/// and the task stays in review.
#[test]
fn auto_fix_holds_required_checks_that_change_between_base_tip_and_repair() {
    auto_fix_table(
        "auto_fix::auto_fix_holds_required_checks_that_change_between_base_tip_and_repair",
        "pending foreign_head stale_rollup",
        |case, row| {
            let (fx, host) = failed_checks_without_prerequisite(row);
            // The reads up to and including the base-tip comparison settle.
            // The current-base recheck, red-base evaluation and repair
            // admission read after it and see the changed answer, which repeats.
            let settled = REQUIRED_READS_BEFORE_REPAIR_ADMISSION;
            let mut outcomes = vec!["success"; settled];
            outcomes.push(case);
            fx.script_required_check_outcomes(&outcomes);
            let error = action(&host, "pr_complete", &auto_fix_input(&fx)).unwrap_err();
            // A rollup on an old commit under the unchanged PR head is no
            // evidence of a move: it holds as inconclusive, like a pending read.
            let refusal = if case == "foreign_head" {
                DeliveryRefusal::HeadChanged
            } else {
                DeliveryRefusal::CheckEvidenceInconclusive
            };
            assert_refusal(&error, refusal, case);
            assert!(
                error.to_string().contains("auto_fix_stopped"),
                "{case}: {error}"
            );
            assert!(
                error.to_string().contains(match case {
                    "pending" => "have not all concluded",
                    "stale_rollup" => "still reports head",
                    _ => "rather than",
                }),
                "{case}: {error}"
            );
            assert_held_refusal(&error, refusal, case);
            assert_eq!(
                fx.required_check_reads(),
                settled + 3,
                "{case}: the current-base recheck, red-base read and repair admission held"
            );
            assert!(repair_attempts(&host).is_empty(), "{case}");
            assert_no_merge_or_landing(&fx, &host, TaskStatus::Review, case);
            if case == "stale_rollup" {
                // The stale answer cleared: fresh evidence names the same
                // head with its failed check, and the next pass admits repair.
                fx.script_required_check_outcomes(&["success"]);
                host.script(
                    "ci.job_log",
                    json!({"log":"error[E0433]: cannot find module `broken`"}),
                );
                let error = action(&host, "pr_complete", &auto_fix_input(&fx)).unwrap_err();
                assert!(
                    orbit_types::workflow::is_pr_auto_fix_check_repair(&error.to_string()),
                    "{case}: {error}"
                );
                assert_eq!(repair_attempts(&host).len(), 1, "{case}");
                assert_no_merge_or_landing(&fx, &host, TaskStatus::Review, case);
            }
        },
    );
}

/// The failed-head policy read goes unread. A quota refusal keeps its local
/// hold, an answer that cannot be read stays held as inconclusive, and only a
/// permission or credential refusal stops unheld.
#[test]
fn auto_fix_required_policy_read_preserves_quota_hold() {
    auto_fix_table(
        "auto_fix::auto_fix_required_policy_read_preserves_quota_hold",
        "quota permission credential eof invalid_json truncated",
        |case, row| {
            let (fx, host) = failed_checks_without_prerequisite(row);
            host.script("required_check_refusal", json!({"at": 4, "kind": case}));
            let error = action(&host, "pr_complete", &auto_fix_input(&fx)).unwrap_err();
            match case {
                "quota" => {
                    let hold = error
                        .private_vcs_failure()
                        .and_then(|failure| failure.read_throttle.as_ref())
                        .and_then(|throttle| throttle.local_core_hold.as_ref())
                        .expect("local quota hold must survive auto-fix");
                    assert_eq!(hold.reset_epoch_seconds, 12345);
                    assert_eq!(
                        hold.fallback,
                        Some(DeliveryRefusal::ForgeObservationUnavailable)
                    );
                }
                "permission" | "credential" => {
                    assert!(matches!(error, OrbitError::Execution(_)), "{case}: {error}");
                }
                _ => assert!(
                    matches!(
                        error,
                        OrbitError::DeliveryRefused {
                            refusal: DeliveryRefusal::CheckEvidenceInconclusive,
                            ..
                        }
                    ),
                    "{case}: {error:?}"
                ),
            }
            assert!(error.to_string().contains("auto_fix_stopped"), "{error}");
            assert!(repair_attempts(&host).is_empty());
            assert_no_merge_or_landing(&fx, &host, TaskStatus::Review, case);
        },
    );
}

/// [ORB-21412] An empty or truncated required-checks answer, or a failed
/// read reporting `unexpected end of JSON input`, is retried a bounded
/// number of times: a transient bad answer recovers without stopping
/// auto-fix, and a persistent one holds the run as inconclusive evidence
/// (retryable by the next auto-fix pass) with the cause named.
#[test]
fn auto_fix_retries_unavailable_required_check_evidence_and_holds_when_persistent() {
    auto_fix_table(
        "auto_fix::auto_fix_retries_unavailable_required_check_evidence_and_holds_when_persistent",
        "empty truncated fail recovered persistent_empty persistent_fail",
        required_check_evidence_case,
    );
}

/// [ORB-21766] A transient (TLS) required-checks read failure after a
/// completion mutation was already recorded (post-recovery) holds as
/// inconclusive check evidence, not a plain auto-fix stop: the read is
/// read-only, so the next pass can re-read the forge and reconcile any
/// earlier mutation from the PR status.
#[test]
fn auto_fix_holds_transient_required_checks_after_completion_mutation() {
    auto_fix_table(
        "auto_fix::auto_fix_holds_transient_required_checks_after_completion_mutation",
        "tls_after_mutation",
        |case, row| {
            let (fx, host) = opened_review(row);
            fx.script_checks(&["success"]);
            seed_auto_fix_history(
                &host,
                orbit_types::workflow::PR_COMPLETION_MUTATION_STARTED_EVENT,
                &json!({"run_id": RUN_ID, "operation": "merge"}),
            );
            fx.script_required_check_outcomes(&["tls"]);
            let error = action(&host, "pr_complete", &auto_fix_input(&fx)).unwrap_err();
            let refusal = DeliveryRefusal::CheckEvidenceInconclusive;
            assert_refusal(&error, refusal, case);
            assert!(
                error.to_string().contains("TLS handshake timeout"),
                "{case}: {error}"
            );
            assert_held_refusal(&error, refusal, case);
            assert!(repair_attempts(&host).is_empty(), "{case}");
            assert_no_merge_or_landing(&fx, &host, TaskStatus::Review, case);
        },
    );
}

/// [ORB-21436] Both the required-checks read and the first failed-log
/// read consume the original completion deadline and hold on expiry.
#[test]
fn auto_fix_required_checks_read_budget_expiry_holds_as_budget_expired() {
    auto_fix_table(
        "auto_fix::auto_fix_required_checks_read_budget_expiry_holds_as_budget_expired",
        "expired first_read",
        |case, row| {
            let (fx, host) = opened_review(row);
            let label = if case == "first_read" {
                plant_head_and_base_ci(
                    &fx,
                    "error[E0433]: cannot find module `candidate_only`\n",
                    ("success", ""),
                );
                fx.script_checks(&["failure"]);
                "prerequisite log"
            } else {
                fx.script_checks(&["success"]);
                "PR required checks"
            };
            let input = waited_auto_fix_input(&fx, 5, Some(5));
            let error = expire_during_read(&host, &input, label, case);
            assert_refusal(&error, DeliveryRefusal::CompletionBudgetExpired, case);
            assert!(repair_attempts(&host).is_empty(), "{case}");
            assert_no_merge_or_landing(&fx, &host, TaskStatus::Review, case);
        },
    );
}

fn required_check_evidence_case(case: &str, row: &std::path::Path) {
    let (fx, host) = opened_review(row);
    fx.script_checks(&["success"]);
    match case {
        "empty" | "truncated" | "fail" => {
            fx.script_required_check_outcomes(&[case, "success"]);
            let answer = run_private_vcs_operation(
                &orbit_common::Env::capture(),
                "pr.required_checks",
                &json!({"pr": "42", "workspace_path": fx.repo}),
            )
            .unwrap();
            assert!(answer["pull_request"].is_object(), "{case}: {answer}");
            assert_eq!(fx.required_check_reads(), 2, "{case}: one bounded retry");
        }
        "recovered" => {
            fx.script_required_check_outcomes(&["empty", "success"]);
            let completed = action(&host, "pr_complete", &auto_fix_input(&fx)).unwrap();
            assert_eq!(
                completed["merge"]["reason"], "auto_fix_mergeable",
                "{case}: {completed}"
            );
            assert!(repair_attempts(&host).is_empty(), "{case}");
            assert_eq!(fx.required_check_reads(), 2, "{case}");
        }
        "persistent_empty" | "persistent_fail" => {
            let outcome = if case == "persistent_empty" {
                "empty"
            } else {
                "fail"
            };
            fx.script_required_check_outcomes(&[outcome]);
            let error = action(&host, "pr_complete", &auto_fix_input(&fx)).unwrap_err();
            let refusal = DeliveryRefusal::CheckEvidenceInconclusive;
            assert_refusal(&error, refusal, case);
            assert!(
                error
                    .to_string()
                    .contains("required-check evidence is unavailable"),
                "{case}: {error}"
            );
            if case == "persistent_fail" {
                assert!(
                    error.to_string().contains("unexpected end of JSON input"),
                    "{case}: {error}"
                );
            }
            assert_held_refusal(&error, refusal, case);
            assert_eq!(
                fx.required_check_reads(),
                3,
                "{case}: the bounded attempt ceiling"
            );
            assert!(repair_attempts(&host).is_empty(), "{case}");
            assert_no_merge_or_landing(&fx, &host, TaskStatus::Review, case);
        }
        _ => unreachable!(),
    }
}

/// A throttled failed-log read waits for the provider's not-before inside the
/// original completion deadline, then reads the same pinned job again and
/// classifies it normally. Persistent throttling, a not-before past the
/// deadline and permission or credential refusals stay held with the
/// original diagnostic, admitting no repair and writing nothing.
#[test]
fn auto_fix_waits_out_a_throttled_failed_log_read_within_the_completion_deadline() {
    auto_fix_table(
        "auto_fix::auto_fix_waits_out_a_throttled_failed_log_read_within_the_completion_deadline",
        "retry_after unknown_reset resumed typed_resume unrelated_decision head_moved persistent \
         beyond_deadline forbidden bad_credentials unauthenticated",
        throttled_log_case,
    );
}

/// A legacy deferral without a not-before is a hold, even beside a newer
/// deferral whose not-before has already passed: the legacy record governs,
/// so the poll holds instead of reading the log again [ORB-25026].
#[test]
fn auto_fix_legacy_read_deferral_beside_an_expired_one_still_holds() {
    auto_fix_table(
        "auto_fix::auto_fix_legacy_read_deferral_beside_an_expired_one_still_holds",
        "legacy_beside_expired",
        throttled_log_case,
    );
}

/// A head log can succeed while its base prerequisite is throttled. The
/// durable wait must bind that base job, while retaining the watched head.
#[test]
fn nested_base_log_throttle_defers_the_bound_prerequisite_read() {
    auto_fix_table(
        "auto_fix::nested_base_log_throttle_defers_the_bound_prerequisite_read",
        "nested_base",
        throttled_log_case,
    );
}

/// A wait this run recorded carries the typed decision, and its note is the
/// one-line summary of that record, not its JSON.
fn assert_produced_deferral(entry: &TaskHistoryEntry) {
    let Some(TaskDecision::PrAutoFixReadDeferred(typed)) = &entry.decision else {
        panic!("a new read deferral is a typed decision: {entry:?}");
    };
    let note = entry.note.as_deref().expect("note");
    assert_eq!(note, typed.history_note());
    assert!(
        !note.contains('\n') && note.chars().count() <= 200,
        "the note is one short line: {note}"
    );
    assert!(
        typed.run_attempt.is_none(),
        "this fixture names no run attempt"
    );
}

fn throttled_log_case(case: &str, row: &std::path::Path) {
    const START_MS: u64 = 1_000_000;
    let (fx, host) = opened_review(row);
    let log = "error[E0433]: cannot find module `candidate_only`\n\
               ##[error]Process completed with exit code 101.\n";
    let base = if case == "nested_base" {
        ("failure", log)
    } else {
        ("success", "")
    };
    plant_head_and_base_ci(&fx, log, base);
    // `until` is the provider clock instant the throttle lifts.
    let (stderr, until) = match case {
        "retry_after" | "head_moved" => (
            format!("{RATE_LIMITED_LOG}\nRetry-After: 120"),
            Some(START_MS + 120_000),
        ),
        "nested_base" => (
            format!("{RATE_LIMITED_LOG}\nRetry-After: 1"),
            Some(START_MS + 1_000),
        ),
        "unknown_reset" | "unrelated_decision" => {
            (RATE_LIMITED_LOG.to_string(), Some(START_MS + 60_000))
        }
        "resumed" | "typed_resume" => (RATE_LIMITED_LOG.to_string(), Some(START_MS + 200_000)),
        "legacy_beside_expired" => (RATE_LIMITED_LOG.to_string(), Some(START_MS + 60_000)),
        "persistent" => (RATE_LIMITED_LOG.to_string(), None),
        "beyond_deadline" => (format!("{RATE_LIMITED_LOG}\nRetry-After: 900"), None),
        "forbidden" => (
            "failed to get run log: HTTP 403: Resource not accessible by integration \
             (https://api.github.com/repos/orbit/test/actions/jobs/12/logs)"
                .to_string(),
            None,
        ),
        "bad_credentials" => (
            "failed to get run log: HTTP 401: Bad credentials \
             (https://api.github.com/repos/orbit/test/actions/jobs/12/logs)"
                .to_string(),
            None,
        ),
        // An unauthenticated limit names an address, not an account: the
        // credential is missing, which waiting cannot fix.
        "unauthenticated" => (
            "failed to get run log: HTTP 403: API rate limit exceeded for 203.0.113.9. \
             (https://api.github.com/repos/orbit/test/actions/jobs/12/logs)"
                .to_string(),
            None,
        ),
        other => panic!("unknown case {other}"),
    };
    let ci = fx.forge.join("commit-ci").join(if case == "nested_base" {
        &fx.base_sha
    } else {
        &fx.candidate
    });
    fs::write(ci.join("log-fault"), stderr).unwrap();
    if let Some(until) = until {
        fs::write(ci.join("log-fault-until"), until.to_string()).unwrap();
    }
    if case == "legacy_beside_expired" {
        // A legacy note with no not-before beside a newer note whose
        // not-before has already passed, for the same head.
        seed_auto_fix_history_decision(
            &host,
            "pr_auto_fix_read_deferred",
            &json!({
                "execution": RUN_ID, "pr": PR_NUMBER, "head_sha": fx.candidate,
                "repository": null, "run_id": 11, "job_id": 12, "run_attempt": null,
                "attempt": 1, "observed_at_ms": START_MS - 120_000,
                "reset": "unknown", "diagnostic": "legacy throttled log read",
            }),
            None,
        );
        seed_auto_fix_history_decision(
            &host,
            "pr_auto_fix_read_deferred",
            &json!({
                "execution": RUN_ID, "pr": PR_NUMBER, "head_sha": fx.candidate,
                "repository": null, "run_id": 11, "job_id": 12, "run_attempt": null,
                "attempt": 2, "observed_at_ms": START_MS - 60_000,
                "not_before_ms": START_MS - 60_000, "reset": "unknown",
                "diagnostic": "expired throttled log read",
            }),
            None,
        );
    }
    if case == "resumed" || case == "typed_resume" || case == "unrelated_decision" {
        // An earlier process of this run recorded the wait and was
        // interrupted before it ended. `resumed` is that note with no
        // decision. `typed_resume` stores a contradictory note beside the
        // decision that actually binds the wait. `unrelated_decision` puts
        // another decision on the same note, which must not be read as one.
        let legacy_note = json!({
            "execution": RUN_ID, "pr": PR_NUMBER, "head_sha": fx.candidate,
            "repository": null, "run_id": 11, "job_id": 12, "run_attempt": null,
            "attempt": 1, "observed_at_ms": START_MS - 60_000,
            "not_before_ms": START_MS + 200_000, "reset": "unknown",
        });
        let (note, decision) = if case == "typed_resume" {
            let typed = PrAutoFixReadDeferral {
                execution: RUN_ID.into(),
                pr: PR_NUMBER.into(),
                head_sha: fx.candidate.clone(),
                repository: None,
                run_id: 11,
                job_id: 12,
                run_attempt: None,
                attempt: 1,
                observed_at_ms: START_MS - 60_000,
                not_before_ms: Some(START_MS + 200_000),
                deadline_ms: START_MS + 600_000,
                reset: PrAutoFixReadReset::Unknown,
                retry_after_seconds: None,
                reset_epoch_seconds: None,
                resource: "unavailable".into(),
                principal: "unavailable".into(),
                request_id: "unavailable".into(),
                diagnostic: Some("typed diagnostic".into()),
            };
            (
                json!({
                    "execution": RUN_ID, "pr": PR_NUMBER, "head_sha": fx.candidate,
                    "repository": null, "run_id": 11, "job_id": 12, "run_attempt": null,
                    "attempt": 9, "observed_at_ms": START_MS - 60_000,
                    "not_before_ms": START_MS, "reset": "unknown",
                    "diagnostic": "note diagnostic must not bind the wait",
                }),
                Some(TaskDecision::PrAutoFixReadDeferred(typed)),
            )
        } else if case == "unrelated_decision" {
            (
                legacy_note,
                Some(TaskDecision::DrainApprovalHeld {
                    classification: "other".into(),
                }),
            )
        } else {
            (legacy_note, None)
        };
        seed_auto_fix_history_decision(&host, "pr_auto_fix_read_deferred", &note, decision);
    }
    fx.script_checks(&["failure"]);
    let input = waited_auto_fix_input(&fx, if case == "nested_base" { 10 } else { 600 }, Some(5));
    let clock = Rc::new(Cell::new(START_MS));
    let forge = fx.forge.clone();
    let (repo, candidate) = (fx.repo.clone(), fx.candidate.clone());
    let moves_head = case == "head_moved";
    let reads_before = fx.status_reads();
    let result = complete_with_retry_probe(&host, &input, &clock, move |millis, now| {
        fs::write(forge.join("clock"), now.to_string()).unwrap();
        let mut calls = fs::OpenOptions::new()
            .append(true)
            .open(forge.join("calls"))
            .unwrap();
        writeln!(calls, "wait {millis}").unwrap();
        if moves_head && !forge.join("head-moved").exists() {
            // Another writer pushes while completion waits.
            let remote = forge.join("remote.git");
            let next = git(
                &repo,
                &[
                    "-c",
                    "user.name=Other",
                    "-c",
                    "user.email=other@example.invalid",
                    "--git-dir",
                    path_str(&remote),
                    "commit-tree",
                    &format!("{candidate}^{{tree}}"),
                    "-p",
                    &candidate,
                    "-m",
                    "foreign push",
                ],
            );
            git(
                &repo,
                &[
                    "--git-dir",
                    path_str(&remote),
                    "update-ref",
                    &format!("refs/heads/{BRANCH}"),
                    &next,
                ],
            );
            fs::write(forge.join("head-moved"), next).unwrap();
        }
    });
    let calls = fx.forge_calls();
    let waits = calls
        .iter()
        .filter_map(|call| call.strip_prefix("wait "))
        .map(|millis| millis.parse::<u64>().unwrap())
        .collect::<Vec<_>>();
    let deferral_entries = read_deferral_entries(&host);
    let deferrals: Vec<Value> = deferral_entries
        .iter()
        .map(|entry| match PrAutoFixReadDeferral::from_entry(entry) {
            Some(record) if entry.decision.is_some() => serde_json::to_value(record).unwrap(),
            _ => serde_json::from_str(entry.note.as_deref().unwrap()).unwrap(),
        })
        .collect();
    let polls = fx.status_reads() - reads_before;
    match case {
        "legacy_beside_expired" => {
            let error = result.expect_err(case);
            assert_refusal(&error, DeliveryRefusal::CheckEvidenceInconclusive, case);
            let error = error.to_string();
            assert!(
                error.contains("legacy throttled log read")
                    && error.contains("the recorded read wait does not end before"),
                "{case}: the legacy record governs the hold: {error}"
            );
            assert!(!is_check_repair(&error), "{case}: no repair: {error}");
            assert!(waits.is_empty(), "{case}: no wait is taken: {calls:?}");
            assert!(
                !calls.iter().any(|call| call == "run view"),
                "{case}: the log is not read again past the legacy hold: {calls:?}"
            );
            assert_eq!(
                deferral_entries.len(),
                2,
                "{case}: no new deferral is recorded"
            );
            assert!(
                repair_attempts(&host).is_empty(),
                "{case}: no attempt is spent"
            );
        }
        "nested_base" => {
            assert!(result.is_err(), "an inherited red base remains held");
            assert_eq!(
                deferrals.len(),
                1,
                "the base prerequisite gets one durable wait"
            );
            assert_eq!(deferrals[0]["head_sha"], fx.candidate);
            assert_eq!(deferrals[0]["run_id"], 21);
            assert_eq!(deferrals[0]["job_id"], 22);
            assert_produced_deferral(&deferral_entries[0]);
            assert_eq!(
                PrAutoFixReadDeferral::from_entry(&deferral_entries[0])
                    .expect("typed base deferral")
                    .run_id,
                21
            );
            assert!(
                waits
                    .first()
                    .is_some_and(|wait| *wait > 0 && *wait <= 1_000)
            );
            assert!(
                host.history(TASK_ID)
                    .iter()
                    .any(|entry| entry.event == "pr_auto_fix_base_red"),
                "the later base read establishes inheritance"
            );
            assert!(repair_attempts(&host).is_empty());
        }
        "retry_after" | "unknown_reset" | "resumed" | "typed_resume" | "unrelated_decision" => {
            let error = result.expect_err(case).to_string();
            assert!(is_check_repair(&error), "{case}: {error}");
            assert!(
                error.contains("candidate_only"),
                "{case}: the re-read log is the repair evidence: {error}"
            );
            let attempts = repair_attempts(&host);
            assert_eq!(attempts.len(), 1, "{case}: one ordinary repair");
            assert_eq!(attempts[0].head_sha, fx.candidate, "{case}");
            let expected_wait = match case {
                "retry_after" => 120_000,
                "unknown_reset" | "unrelated_decision" => 60_000,
                _ => 200_000,
            };
            let [wait] = waits.as_slice() else {
                panic!("{case}: one bounded wait, no busy loop: {calls:?}");
            };
            assert!(
                wait + 50 >= expected_wait && *wait <= expected_wait,
                "{case}: waits for the provider's not-before ({wait}ms)"
            );
            let first_wait = calls
                .iter()
                .position(|call| call.starts_with("wait "))
                .unwrap();
            assert!(
                calls[first_wait..].iter().any(|call| call == "run view"),
                "{case}: the same pinned log is read again after the wait: {calls:?}"
            );
            assert!(
                calls[..first_wait]
                    .iter()
                    .filter(|call| *call == "run view")
                    .count()
                    <= usize::from(case != "resumed" && case != "typed_resume"),
                "{case}: the first throttled answer ends the poll's log reads: {calls:?}"
            );
            if case == "resumed" || case == "typed_resume" {
                assert!(
                    !calls[..first_wait].iter().any(|call| call == "run view"),
                    "{case}: no log read before the recorded not-before: {calls:?}"
                );
                assert_eq!(deferrals.len(), 1, "{case}: no new deferral is recorded");
                let entry = &deferral_entries[0];
                let typed = PrAutoFixReadDeferral::from_entry(entry)
                    .expect("the recorded wait is readable");
                assert_eq!(typed.run_id, 11, "{case}");
                assert_eq!(typed.job_id, 12, "{case}");
                assert_eq!(typed.run_attempt, None, "{case}");
                assert_eq!(typed.attempt, 1, "{case}");
                assert_eq!(typed.reset, PrAutoFixReadReset::Unknown, "{case}");
                assert_eq!(
                    typed.effective_not_before_ms(),
                    START_MS + 200_000,
                    "{case}"
                );
                if case == "resumed" {
                    assert!(
                        entry.decision.is_none(),
                        "{case}: the legacy note has no decision"
                    );
                    assert!(typed.diagnostic.is_none(), "{case}");
                } else {
                    assert_eq!(
                        typed.diagnostic.as_deref(),
                        Some("typed diagnostic"),
                        "{case}"
                    );
                    let note = entry.note.as_deref().expect("note");
                    assert!(
                        note.contains("note diagnostic must not bind the wait"),
                        "{case}: the note keeps the contradictory diagnostic"
                    );
                    assert_ne!(
                        note,
                        serde_json::to_string(&typed).unwrap(),
                        "{case}: the decision, not the note, bound the wait"
                    );
                    assert!(
                        !error.contains("note diagnostic must not bind the wait"),
                        "{case}: diagnostic text did not become the outcome"
                    );
                }
            } else if case == "unrelated_decision" {
                assert_eq!(
                    deferrals.len(),
                    2,
                    "{case}: the note was not a deferral: {deferrals:?}"
                );
                assert!(
                    PrAutoFixReadDeferral::from_entry(&deferral_entries[0]).is_none(),
                    "{case}: another decision is not read from the note"
                );
                assert_produced_deferral(&deferral_entries[1]);
                assert_eq!(deferrals[1]["attempt"], 1, "{case}");
                assert_eq!(deferrals[1]["run_id"], 11, "{case}");
                assert_eq!(deferrals[1]["job_id"], 12, "{case}");
            } else {
                let [deferral] = deferrals.as_slice() else {
                    panic!("{case}: one durable deferral: {deferrals:?}");
                };
                assert_eq!(deferral["execution"], RUN_ID, "{case}");
                assert_eq!(deferral["pr"], PR_NUMBER, "{case}");
                assert_eq!(deferral["head_sha"], fx.candidate, "{case}");
                assert_eq!(deferral["run_id"], 11, "{case}");
                assert_eq!(deferral["job_id"], 12, "{case}");
                assert_eq!(deferral["attempt"], 1, "{case}");
                assert_eq!(deferral["principal"], "user ID 270255973", "{case}");
                assert_eq!(deferral["request_id"], "unavailable", "{case}");
                assert_eq!(
                    deferral["reset"],
                    if case == "retry_after" {
                        "provider"
                    } else {
                        "unknown"
                    },
                    "{case}"
                );
                assert!(
                    deferral["not_before_ms"].as_u64().unwrap()
                        < deferral["deadline_ms"].as_u64().unwrap(),
                    "{case}: the wait fits the original deadline: {deferral}"
                );
                assert!(
                    deferral["diagnostic"]
                        .as_str()
                        .unwrap()
                        .contains("API rate limit exceeded"),
                    "{case}: the original diagnostic is kept: {deferral}"
                );
                assert_produced_deferral(&deferral_entries[0]);
            }
        }
        _ => {
            let error = result.expect_err(case);
            let refusal = DeliveryRefusal::CheckEvidenceInconclusive;
            if case != "head_moved" {
                assert_refusal(&error, refusal, case);
            }
            let error = error.to_string();
            assert!(!is_check_repair(&error), "{case}: no repair: {error}");
            assert!(
                repair_attempts(&host).is_empty(),
                "{case}: no attempt is spent"
            );
            match case {
                "head_moved" => {
                    let wait = calls
                        .iter()
                        .position(|call| call.starts_with("wait "))
                        .unwrap();
                    assert!(
                        !calls[wait..].iter().any(|call| call == "run view"),
                        "{case}: the replaced head's log is never read again: {calls:?}"
                    );
                    assert_eq!(deferral_entries.len(), 1, "{case}");
                    assert_produced_deferral(&deferral_entries[0]);
                }
                "persistent" => {
                    assert_eq!(
                        waits,
                        vec![60_000, 120_000, 240_000],
                        "{case}: bounded conservative backoff with an unknown reset"
                    );
                    assert_eq!(deferrals.len(), 3, "{case}: each wait is recorded");
                    for entry in &deferral_entries {
                        assert_produced_deferral(entry);
                    }
                    assert!(
                        error.contains("API rate limit exceeded")
                            && error.contains("could not be read"),
                        "{case}: the original failure is kept: {error}"
                    );
                    assert!(
                        clock.get() < START_MS + 600_000,
                        "{case}: the original deadline is never extended"
                    );
                }
                "beyond_deadline" => {
                    assert!(waits.is_empty(), "{case}: no wait past the deadline");
                    assert!(
                        error.contains("API rate limit exceeded")
                            && error.contains("completion deadline"),
                        "{case}: {error}"
                    );
                }
                _ => {
                    assert!(waits.is_empty(), "{case}: a refusal is not waited on");
                    assert!(deferrals.is_empty(), "{case}: nothing is deferred");
                    assert!(error.contains("could not be read"), "{case}: {error}");
                    assert_eq!(polls, 1, "{case}: the refusal is not observed again");
                }
            }
        }
    }
    assert_eq!(fx.remote_tip(BASE), fx.base_sha, "{case}: base unchanged");
    assert_no_merge_or_landing(&fx, &host, TaskStatus::Review, case);
}

/// The moved-base comparison is another read-only diagnosis boundary. Neither
/// a head nor tip-log throttle may fall through into candidate repair.
#[test]
fn moved_base_log_throttle_retains_its_deadline_and_exact_read_identity() {
    auto_fix_table(
        "auto_fix::moved_base_log_throttle_retains_its_deadline_and_exact_read_identity",
        "head tip deadline",
        |case, row| {
            const START: u64 = 1_000_000;
            let (fx, host) = opened_review(row);
            let signature = "error[E0433]: cannot find module `broken_base`\n";
            plant_head_and_base_ci(&fx, signature, ("success", ""));
            fx.advance_base();
            let tip = fx.local_tip(BASE);
            plant_commit_ci(&fx, &tip, 31, "failure", signature);
            let fault_head = case == "head";
            let ci = fx
                .forge
                .join("commit-ci")
                .join(if fault_head { &fx.candidate } else { &tip });
            let seconds = if case == "deadline" { 900 } else { 1 };
            fs::write(
                ci.join("log-fault"),
                format!("{RATE_LIMITED_LOG}\nRetry-After: {seconds}"),
            )
            .unwrap();
            fs::write(
                ci.join("log-fault-until"),
                (START + seconds * 1000).to_string(),
            )
            .unwrap();
            if fault_head {
                fs::write(ci.join("log-fault-after-reads"), "1").unwrap();
            }
            fx.script_checks(&["failure"]);
            let input = waited_auto_fix_input(&fx, 10, Some(5));
            let clock = Rc::new(Cell::new(START));
            let forge = fx.forge.clone();
            let first_wait = std::cell::Cell::new(true);
            let fault_counter = ci.join("log-read-count");
            let result = complete_with_retry_probe(&host, &input, &clock, move |_, now| {
                if fault_head && first_wait.replace(false) {
                    assert_eq!(
                        fs::read_to_string(&fault_counter).unwrap().trim(),
                        "2",
                        "the first throttle stops this poll before a second early head-log read"
                    );
                }
                fs::write(forge.join("clock"), now.to_string()).unwrap();
            });
            assert!(result.is_err(), "the red base is never merged");
            let deferral_entries = read_deferral_entries(&host);
            let deferrals: Vec<Value> = deferral_entries
                .iter()
                .map(|entry| {
                    serde_json::to_value(PrAutoFixReadDeferral::from_entry(entry).unwrap()).unwrap()
                })
                .collect();
            if case == "deadline" {
                assert!(
                    deferrals.is_empty(),
                    "no wait can exceed the original deadline"
                );
                assert!(matches!(
                    result,
                    Err(OrbitError::DeliveryRefused {
                        refusal: DeliveryRefusal::CheckEvidenceInconclusive,
                        ..
                    })
                ));
            } else {
                assert_eq!(
                    deferrals.len(),
                    1,
                    "one durable wait for the moved-base diagnosis"
                );
                let run_id = if fault_head { 11 } else { 31 };
                let job_id = if fault_head { 12 } else { 32 };
                assert_eq!(deferrals[0]["head_sha"], fx.candidate);
                assert_eq!(deferrals[0]["run_id"], run_id);
                assert_eq!(deferrals[0]["job_id"], job_id);
                assert_produced_deferral(&deferral_entries[0]);
                let typed = PrAutoFixReadDeferral::from_entry(&deferral_entries[0])
                    .expect("typed moved-base deferral");
                assert_eq!(typed.head_sha, fx.candidate);
                assert_eq!(typed.run_id, run_id);
                assert_eq!(typed.job_id, job_id);
                assert_eq!(typed.run_attempt, None);
                assert_eq!(typed.reset, PrAutoFixReadReset::Provider);
                assert!(typed.effective_not_before_ms() < typed.deadline_ms);
                assert!(
                    host.history(TASK_ID)
                        .iter()
                        .any(|entry| entry.event == "pr_auto_fix_base_red"),
                    "later evidence establishes the red tip"
                );
            }
            assert!(
                repair_attempts(&host).is_empty(),
                "unreadable base evidence cannot admit repair"
            );
            assert!(
                !host
                    .history(TASK_ID)
                    .iter()
                    .any(|entry| entry.event == "pr_auto_fix_base_refresh")
            );
            assert_eq!(fx.remote_tip(BASE), tip);
            assert_no_merge_or_landing(&fx, &host, TaskStatus::Review, case);
        },
    );
}

/// A required waiter hands the repair authenticated leaf evidence or explains its absence.
#[test]
fn auto_fix_includes_authenticated_waiter_dependency_failure() {
    auto_fix_table(
        "auto_fix::auto_fix_includes_authenticated_waiter_dependency_failure",
        "valid large unreadable proof malformed forged ordinary",
        |case, row| {
            let (fx, host, _) = super::ci_rerun::fixture(row);
            let path = fx.forge.join("retry-config.json");
            let mut config: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            config["required"] = json!(["lint"]);
            match case {
                "unreadable" => config["log_404_jobs"] = json!([1000]),
                "proof" => config["incomplete_proof"] = json!(true),
                "forged" => config["changed_helper"] = json!(true),
                _ => {}
            }
            fs::write(path, serde_json::to_vec(&config).unwrap()).unwrap();
            let mut dependency_log =
                "test\tTests\terror: distinctive dependency failure\n".to_string();
            if case == "large" {
                dependency_log.push_str(&"test\tTests\tmore diagnostic output\n".repeat(120));
            }
            fs::write(fx.forge.join("retry-log-1000"), dependency_log).unwrap();
            if case == "malformed" {
                fs::write(fx.forge.join("retry-log-1001"),
                    "lint\tWait\terror: waiter fallback\nlint\tWait\torbit-dependency-evidence:{invalid}\n").unwrap();
            } else if case == "ordinary" {
                fs::write(
                    fx.forge.join("retry-log-1001"),
                    "lint\tWait\terror: ordinary check failure\n",
                )
                .unwrap();
            }
            let error = super::complete_with_logical_clock(&host, &auto_fix_input(&fx))
                .unwrap_err()
                .to_string();
            assert!(is_check_repair(&error), "{case}: {error}");
            assert!(fx.forge_lines("retry-sends").is_empty(), "{case}");
            assert!(
                host.history(TASK_ID)
                    .iter()
                    .all(|entry| entry.event != orbit_types::workflow::CI_RERUN_RESERVED_EVENT),
                "{case}"
            );
            assert_eq!(repair_attempts(&host).len(), 1, "{case}");
            // Completion can append an independent CI rerun diagnostic.
            let evidence = error
                .split_once("; CI retry diagnostic:")
                .map_or(error.as_str(), |(evidence, _)| evidence);
            let (detail, excerpt) = evidence.split_once("log excerpt:\n").unwrap();
            if matches!(case, "valid" | "large") {
                assert!(
                    excerpt.contains("distinctive dependency failure")
                        && excerpt.contains("CI / test (run 700, job 1000)")
                        && !detail.contains("dependency evidence unavailable"),
                    "{case}: {error}"
                );
            } else {
                assert!(
                    !error.contains("distinctive dependency failure"),
                    "{case}: {error}"
                );
                assert!(
                    excerpt.contains(match case {
                        "malformed" => "waiter fallback",
                        "ordinary" => "ordinary check failure",
                        _ => "orbit-dependency-evidence",
                    }),
                    "{case}: {error}"
                );
                match case {
                    "unreadable" => assert!(
                        detail.contains("could not read the log for failed job 1000 in run 700")
                            && !detail.contains("HTTP 404"),
                        "{case}: {error}"
                    ),
                    "proof" => assert!(
                        detail.contains("complete-set proof is unavailable")
                            && detail.contains("(run 700, job 1001)")
                            && !detail.contains("(run 700, job 1000)"),
                        "{case}: {error}"
                    ),
                    "malformed" | "ordinary" => assert!(
                        !detail.contains("dependency evidence unavailable"),
                        "{case}: {error}"
                    ),
                    _ => {}
                }
            }
            assert!(
                excerpt.len() <= 2048,
                "{case}: excerpt exceeds the per-job limit: {}",
                excerpt.len()
            );
            assert!(
                error.len() < 12000,
                "repair evidence remains bounded: {}",
                error.len()
            );
        },
    );
}

/// Multi-partition waiter repair evidence lists every failed job in the run,
/// reports still-running siblings as pending with an incomplete inventory at
/// deadline, and preserves all authentication and scope rejections.
#[test]
fn auto_fix_names_every_failed_sibling_partition_and_preserves_rejections() {
    auto_fix_table(
        "auto_fix::auto_fix_names_every_failed_sibling_partition_and_preserves_rejections",
        "multi_completed single_only multi_large_budget pending_at_deadline foreign_excluded step_fallback_inconclusive forged_multi final_recovery_multi",
        |case, row| {
            let (fx, host, _) = super::ci_rerun::fixture(row);
            let path = fx.forge.join("retry-config.json");
            let mut config: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            config["required"] = json!(["lint"]);
            config["job_names"] = json!(["test", "lint", "part7", "part11", "passing"]);
            config["job_steps"] = json!({
                "test": "Step 6",
                "lint": "Wait",
                "part7": "Step 7",
                "part11": "Step 11",
                "passing": "Step Pass",
            });
            let multi_fail = !matches!(case, "single_only" | "step_fallback_inconclusive");
            config["conclusions"] = json!({
                "test": "failure",
                "lint": "failure",
                "part7": if multi_fail { "failure" } else { "success" },
                "part11": if multi_fail { "failure" } else { "success" },
                "passing": "success",
            });
            match case {
                "multi_completed" => {
                    // Siblings 7 and 11 are still running during initial snapshots
                    // and complete as failed on a fresh listing within the deadline.
                    config["pending_jobs"] = json!({"part7": 4, "part11": 4});
                }
                "pending_at_deadline" => {
                    config["pending_jobs"] = json!({"part7": Value::Null});
                }
                "foreign_excluded" => {
                    // Even if the foreign jobs' logs are 404, repair evidence still
                    // authenticates the valid run because foreign jobs are excluded.
                    config["log_404_jobs"] = json!([2001, 2002, 2003]);
                    let foreign_head = "0".repeat(40);
                    let foreign_job =
                        |id: u64, run_id: u64, attempt: u64, sha: &str, name: &str| {
                            json!({
                                "id": id,
                                "run_id": run_id,
                                "run_attempt": attempt,
                                "head_sha": sha,
                                "name": name,
                                "status": "completed",
                                "conclusion": "failure",
                                "started_at": "2026-10-29T10:00:00Z",
                                "completed_at": "2026-10-29T10:01:00Z",
                                "steps": [{
                                    "name": "Foreign Step",
                                    "number": 1,
                                    "status": "completed",
                                    "conclusion": "failure",
                                }],
                            })
                        };
                    config["extra_commit_runs"] = json!([
                        {
                            "run": {
                                "id": 702,
                                "workflow_id": 601,
                                "run_attempt": 1,
                                "head_sha": fx.candidate,
                            },
                            "jobs": [foreign_job(2001, 702, 1, &fx.candidate, "foreign-run")],
                        },
                        {
                            "run": {
                                "id": 700,
                                "workflow_id": 600,
                                "run_attempt": 2,
                                "head_sha": fx.candidate,
                            },
                            "jobs": [foreign_job(2002, 700, 2, &fx.candidate, "foreign-attempt")],
                        },
                        {
                            "run": {
                                "id": 700,
                                "workflow_id": 600,
                                "run_attempt": 1,
                                "head_sha": foreign_head,
                            },
                            "jobs": [foreign_job(2003, 700, 1, &foreign_head, "foreign-head")],
                        },
                    ]);
                }
                "forged_multi" => {
                    config["changed_helper"] = json!(true);
                }
                _ => {}
            }
            fs::write(&path, serde_json::to_vec(&config).unwrap()).unwrap();

            let mut part6_log = "test\tStep 6\terror: failure in partition 6\n".to_string();
            let mut part7_log = "part7\tStep 7\terror: failure in partition 7\n".to_string();
            let mut part11_log = "part11\tStep 11\terror: failure in partition 11\n".to_string();
            if case == "multi_large_budget" {
                part6_log.push_str(&"test\tStep 6\tmore part 6 output\n".repeat(120));
                part7_log.push_str(&"part7\tStep 7\tmore part 7 output\n".repeat(120));
                part11_log.push_str(&"part11\tStep 11\tmore part 11 output\n".repeat(120));
            }
            fs::write(fx.forge.join("retry-log-1000"), part6_log).unwrap();
            fs::write(fx.forge.join("retry-log-1002"), part7_log).unwrap();
            fs::write(fx.forge.join("retry-log-1003"), part11_log).unwrap();
            if case == "foreign_excluded" {
                fs::write(
                    fx.forge.join("retry-log-2001"),
                    "foreign-run\tForeign Step\terror: foreign run failure\n",
                )
                .unwrap();
                fs::write(
                    fx.forge.join("retry-log-2002"),
                    "foreign-attempt\tForeign Step\terror: foreign attempt failure\n",
                )
                .unwrap();
                fs::write(
                    fx.forge.join("retry-log-2003"),
                    "foreign-head\tForeign Step\terror: foreign head failure\n",
                )
                .unwrap();
            }
            if case == "step_fallback_inconclusive" {
                fs::write(
                    fx.forge.join("retry-log-1001"),
                    "lint\tWait\t##[group]Run check\nlint\tWait\t##[endgroup]\nlint\tWait\t##[error]Process completed with exit code 1.\n",
                )
                .unwrap();
                let err = super::complete_with_logical_clock(&host, &auto_fix_input(&fx))
                    .expect_err("step_fallback log must remain inconclusive");
                assert!(
                    matches!(
                        &err,
                        OrbitError::DeliveryRefused {
                            refusal: DeliveryRefusal::CheckEvidenceInconclusive,
                            message,
                            ..
                        } if message.contains("names no emitted diagnostic")
                    ),
                    "{case}: expected CheckEvidenceInconclusive, got {err:?}"
                );
                assert!(repair_attempts(&host).is_empty(), "{case}");
                return;
            }
            if case == "final_recovery_multi" {
                let host = DeliveryHost::new(&fx.repo, TaskStatus::Review);
                host.publish_pr(TASK_ID);
                seed_spent(&host, 1, PrAutoFixBlocker::FailedChecks, RUN_ID);
                script_workspace_checkpoint(&fx, &host);
                host.script(
                    "test_final_decision",
                    json!({
                        "decision": "escalate",
                        "diagnosis": "inspect all partitions",
                        "human_action": "repair",
                    }),
                );
                let job = completion_with_final_recovery(&auto_fix_input(&fx), false);
                let outcome = run_job(
                    &host,
                    job,
                    &[
                        ("checkpoint", "test_checkpoint"),
                        ("pr_complete", "pr_complete"),
                        ("decide", "test_final_decision"),
                    ],
                    RUN_ID,
                    json!({"task_ids": [TASK_ID]}),
                    None,
                );
                assert!(!matches!(&outcome, Ok(outcome) if outcome.success));
                let recovery = host
                    .scripted_inputs
                    .lock()
                    .unwrap()
                    .get("test_final_decision")
                    .cloned()
                    .expect("final recovery must receive multi-partition evidence");
                let failures = recovery["required_check_failures"]["failed_checks"]
                    .as_array()
                    .unwrap();
                let evidence = failures
                    .iter()
                    .find(|entry| entry["name"] == "lint")
                    .and_then(|entry| entry["evidence"].as_str())
                    .expect("lint failure evidence");
                let (detail, excerpt) = evidence.split_once("log excerpt:\n").unwrap();
                assert!(
                    !detail.contains("dependency evidence unavailable"),
                    "{evidence}"
                );
                for expected in [
                    "CI / test (run 700, job 1000)",
                    "Step 6",
                    "failure in partition 6",
                    "CI / part7 (run 700, job 1002)",
                    "Step 7",
                    "failure in partition 7",
                    "CI / part11 (run 700, job 1003)",
                    "Step 11",
                    "failure in partition 11",
                ] {
                    assert!(
                        excerpt.contains(expected),
                        "missing {expected} in {evidence}"
                    );
                }
                assert!(
                    !excerpt.contains("CI / lint (run 700, job 1001)"),
                    "{evidence}"
                );
                assert!(excerpt.len() <= 2048, "excerpt length: {}", excerpt.len());
                return;
            }

            let input = if matches!(case, "multi_completed" | "pending_at_deadline") {
                waited_auto_fix_input(&fx, 10, None)
            } else {
                auto_fix_input(&fx)
            };
            let error = super::complete_with_logical_clock(&host, &input)
                .unwrap_err()
                .to_string();
            assert!(is_check_repair(&error), "{case}: {error}");
            assert!(fx.forge_lines("retry-sends").is_empty(), "{case}");
            assert_eq!(repair_attempts(&host).len(), 1, "{case}");
            let evidence = error
                .split_once("; CI retry diagnostic:")
                .map_or(error.as_str(), |(evidence, _)| evidence);
            let (detail, excerpt) = evidence.split_once("log excerpt:\n").unwrap();
            assert!(
                excerpt.len() <= 2048,
                "{case}: excerpt exceeds the per-job limit: {}",
                excerpt.len()
            );
            assert!(error.len() < 12000, "{case}: error length {}", error.len());

            match case {
                "multi_completed" | "multi_large_budget" | "foreign_excluded" => {
                    assert!(
                        !detail.contains("dependency evidence unavailable"),
                        "{case}: {error}"
                    );
                    for expected in [
                        "CI / test (run 700, job 1000)",
                        "Step 6",
                        "failure in partition 6",
                        "CI / part7 (run 700, job 1002)",
                        "Step 7",
                        "failure in partition 7",
                        "CI / part11 (run 700, job 1003)",
                        "Step 11",
                        "failure in partition 11",
                    ] {
                        assert!(
                            excerpt.contains(expected),
                            "{case}: missing {expected} in {error}"
                        );
                    }
                    assert!(
                        !excerpt.contains("CI / passing") && !excerpt.contains("job 1004"),
                        "{case}: passing sibling must not appear: {error}"
                    );
                    assert!(
                        !excerpt.contains("CI / lint (run 700, job 1001)"),
                        "{case}: waiter must not be counted as a root failure: {error}"
                    );
                    if case == "foreign_excluded" {
                        for forbidden in [
                            "foreign-run",
                            "foreign-attempt",
                            "foreign-head",
                            "foreign run failure",
                            "foreign attempt failure",
                            "foreign head failure",
                            "job 2001",
                            "job 2002",
                            "job 2003",
                        ] {
                            assert!(
                                !error.contains(forbidden),
                                "{case}: foreign job leaked ({forbidden}): {error}"
                            );
                        }
                    }
                }
                "single_only" => {
                    assert!(
                        !detail.contains("dependency evidence unavailable"),
                        "{case}: {error}"
                    );
                    for expected in [
                        "CI / test (run 700, job 1000)",
                        "Step 6",
                        "failure in partition 6",
                    ] {
                        assert!(
                            excerpt.contains(expected),
                            "{case}: missing {expected} in {error}"
                        );
                    }
                    for forbidden in [
                        "part7",
                        "part11",
                        "passing",
                        "job 1002",
                        "job 1003",
                        "job 1004",
                        "CI / lint (run 700, job 1001)",
                    ] {
                        assert!(
                            !excerpt.contains(forbidden),
                            "{case}: unexpected {forbidden} in {error}"
                        );
                    }
                }
                "pending_at_deadline" => {
                    assert!(
                        detail.contains("dependency evidence unavailable"),
                        "{case}: {error}"
                    );
                    assert!(
                        detail.contains("inventory is incomplete"),
                        "{case}: must report incomplete inventory: {error}"
                    );
                    assert!(
                        detail.contains("CI / part7")
                            && detail.contains("job 1002")
                            && detail.contains("pending: in_progress"),
                        "{case}: must report in_progress sibling as pending: {error}"
                    );
                    assert!(
                        excerpt.contains("orbit-dependency-evidence")
                            && !error.contains("failure in partition 6"),
                        "{case}: must not emit authenticated dependency excerpt: {error}"
                    );
                }
                "forged_multi" => {
                    assert!(
                        detail.contains("dependency evidence unavailable"),
                        "{case}: {error}"
                    );
                    assert!(
                        excerpt.contains("orbit-dependency-evidence"),
                        "{case}: {error}"
                    );
                    for forbidden in [
                        "failure in partition 6",
                        "failure in partition 7",
                        "failure in partition 11",
                    ] {
                        assert!(
                            !error.contains(forbidden),
                            "{case}: unauthenticated waiter must not leak {forbidden}: {error}"
                        );
                    }
                }
                _ => unreachable!("unhandled case {case}"),
            }
        },
    );
}
