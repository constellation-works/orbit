use chrono::{DateTime, Utc};
use serde_json::{Value, json};

use super::support::{FakeQueries, input, run};
use crate::executor::automation::ci::collect::{collect, collect_at};
use crate::executor::automation::ci::history::RetryableHistory;
use crate::executor::automation::ci::query::LogScope;

const FAILING: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

const REPAIRED: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

const LATER: &str = "cccccccccccccccccccccccccccccccccccccccc";

/// When every held run below finished, as GitHub reports a completed run's
/// last update.
const RED_COMPLETED_AT: &str = "2026-10-07T02:45:00Z";

const CI_JOB: &str = "Check / Clippy / Test";

const CI_STEP: &str = "Run CI guardrails";

fn at(time: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(time)
        .expect("fixture time")
        .with_timezone(&Utc)
}

/// Collect as of `now`, so the hold window is measured against a fixed clock.
fn collect_as_of(queries: &FakeQueries, input: &Value, now: &str) -> Value {
    json!(
        collect_at(
            queries,
            input,
            &mut RetryableHistory::default(),
            "direct-collection",
            at(now),
        )
        .expect("collect")
    )
}

fn completed_at(mut run: Value, time: &str) -> Value {
    run["updated_at"] = json!(time);
    run
}

fn run_ids(evidence: &Value, key: &str) -> Vec<u64> {
    evidence[key]
        .as_array()
        .unwrap_or_else(|| panic!("{key} is a list"))
        .iter()
        .filter_map(|entry| entry["run_id"].as_u64())
        .collect()
}

fn red_run_with_successor(successor_status: &str) -> FakeQueries {
    FakeQueries::authenticated()
        .with_head("topic", REPAIRED)
        .with_runs(vec![vec![
            run(
                201,
                "CI",
                REPAIRED,
                successor_status,
                None,
                "2026-10-07T02:35:00Z",
            ),
            completed_at(
                run(
                    200,
                    "CI",
                    FAILING,
                    "completed",
                    Some("failure"),
                    "2026-10-07T02:10:00Z",
                ),
                RED_COMPLETED_AT,
            ),
        ]])
}

#[test]
fn red_run_is_held_while_a_descendant_push_run_of_its_workflow_is_in_flight() {
    for status in ["in_progress", "queued"] {
        let queries = red_run_with_successor(status).with_ancestor(FAILING, REPAIRED);

        // Ten minutes after the red run completed: inside the default window.
        let evidence = collect_as_of(&queries, &input(), "2026-10-07T02:55:00Z");

        assert!(
            run_ids(&evidence, "current_failures").is_empty(),
            "{status}"
        );
        assert_eq!(evidence["outcome_hint"], json!("no_current_failure"));
        let pending = &evidence["pending_supersession"];
        assert_eq!(run_ids(&evidence, "pending_supersession"), [200]);
        assert_eq!(
            pending[0]["reason"],
            json!("newer_descendant_run_in_flight")
        );
        assert_eq!(pending[0]["pending_on"]["run_id"], json!(201));
        assert_eq!(pending[0]["pending_on"]["status"], json!(status));
        assert_eq!(
            pending[0]["pending_on"]["reported_head_sha"],
            json!(REPAIRED)
        );
        assert_eq!(pending[0]["event_reported_head_sha"], json!(FAILING));
        assert_eq!(
            pending[0]["pending_since"],
            json!(at(RED_COMPLETED_AT).to_rfc3339())
        );
        assert_eq!(pending[0]["window_minutes"], json!(30));
        assert_eq!(
            evidence["summary"]["pending_supersession_run_ids"],
            json!([200])
        );
        // The held run spent no log read: there is nothing to file from it yet.
        assert!(queries.log_reads.lock().expect("log reads").is_empty());
    }
}

#[test]
fn red_run_stays_current_when_the_in_flight_run_is_not_a_proven_descendant() {
    // Neither a rewritten branch nor an unanswerable ancestry query is proof
    // that the newer run carries a repair.
    for queries in [
        red_run_with_successor("in_progress"),
        red_run_with_successor("in_progress").with_unknown_commit(REPAIRED),
    ] {
        let evidence =
            collect(&queries, &input(), &mut RetryableHistory::default()).expect("collect");

        assert_eq!(run_ids(&evidence, "current_failures"), [200]);
        assert!(run_ids(&evidence, "pending_supersession").is_empty());
    }

    // A rerun of the failing commit itself is no newer code.
    let queries = FakeQueries::authenticated()
        .with_head("topic", FAILING)
        .with_runs(vec![vec![
            run(
                201,
                "CI",
                FAILING,
                "in_progress",
                None,
                "2026-10-07T02:35:00Z",
            ),
            run(
                200,
                "CI",
                FAILING,
                "completed",
                Some("failure"),
                "2026-10-07T02:10:00Z",
            ),
        ]])
        .with_ancestor(FAILING, FAILING);
    let evidence = collect(&queries, &input(), &mut RetryableHistory::default()).expect("collect");
    assert_eq!(run_ids(&evidence, "current_failures"), [200]);
}

#[test]
fn newest_completed_descendant_failure_is_current_and_older_red_runs_stay_superseded() {
    let queries = FakeQueries::authenticated()
        .with_head("topic", LATER)
        .with_runs(vec![vec![
            run(
                202,
                "CI",
                LATER,
                "completed",
                Some("failure"),
                "2026-10-07T02:50:00Z",
            ),
            run(
                200,
                "CI",
                FAILING,
                "completed",
                Some("failure"),
                "2026-10-07T02:10:00Z",
            ),
        ]])
        .with_ancestor(FAILING, LATER);

    let evidence = collect(&queries, &input(), &mut RetryableHistory::default()).expect("collect");

    assert_eq!(run_ids(&evidence, "current_failures"), [202]);
    assert!(run_ids(&evidence, "pending_supersession").is_empty());
    assert_eq!(run_ids(&evidence, "stale_or_superseded"), [200]);

    // Once the descendant run goes green, the older failure is suppressed.
    let queries = FakeQueries::authenticated()
        .with_head("topic", REPAIRED)
        .with_runs(vec![vec![
            run(
                201,
                "CI",
                REPAIRED,
                "completed",
                Some("success"),
                "2026-10-07T02:35:00Z",
            ),
            run(
                200,
                "CI",
                FAILING,
                "completed",
                Some("failure"),
                "2026-10-07T02:10:00Z",
            ),
        ]])
        .with_ancestor(FAILING, REPAIRED);
    let evidence = collect(&queries, &input(), &mut RetryableHistory::default()).expect("collect");
    assert!(run_ids(&evidence, "current_failures").is_empty());
    assert!(run_ids(&evidence, "pending_supersession").is_empty());
    assert_eq!(
        evidence["stale_or_superseded"][0]["superseded_by"]["run_id"],
        json!(201)
    );
}

#[test]
fn held_red_run_is_released_once_it_has_waited_past_the_window() {
    let queries = red_run_with_successor("queued").with_ancestor(FAILING, REPAIRED);

    // Thirty-five minutes after the red run completed, its successor is still
    // queued: the failure is filed anyway, naming the run it waited on.
    let evidence = collect_as_of(&queries, &input(), "2026-10-07T03:20:00Z");

    assert!(run_ids(&evidence, "pending_supersession").is_empty());
    assert_eq!(run_ids(&evidence, "current_failures"), [200]);
    let held = &evidence["current_failures"][0]["held_past_window"];
    assert_eq!(held["pending_on"]["run_id"], json!(201));
    assert_eq!(held["pending_on"]["status"], json!("queued"));
    assert_eq!(held["pending_on"]["reported_head_sha"], json!(REPAIRED));
    assert_eq!(
        held["pending_since"],
        json!(at(RED_COMPLETED_AT).to_rfc3339())
    );
    assert_eq!(held["window_minutes"], json!(30));

    // The window is the caller's to widen.
    let mut wide = input();
    wide["pending_supersession_window_minutes"] = json!(60);
    let queries = red_run_with_successor("queued").with_ancestor(FAILING, REPAIRED);
    let evidence = collect_as_of(&queries, &wide, "2026-10-07T03:20:00Z");
    assert_eq!(run_ids(&evidence, "pending_supersession"), [200]);
    assert_eq!(
        evidence["pending_supersession"][0]["window_minutes"],
        json!(60)
    );
}

/// A failed-step log of Orbit's single CI guardrails step, as `gh run view
/// --log-failed` prints it, failing with `diagnostic` at `location`.
fn guardrails_log(at: &str, diagnostic: &str, location: &str) -> String {
    [
        "##[group]Run ./scripts/ci/ci-guardrails.sh",
        "##[endgroup]",
        diagnostic,
        location,
        "##[error]Process completed with exit code 101.",
    ]
    .iter()
    .map(|line| format!("{CI_JOB}\t{CI_STEP}\t{at} {line}\n"))
    .collect()
}

/// A `cargo doc` broken intra-doc link.
fn doc_link_log(at: &str, line: u32) -> String {
    guardrails_log(
        at,
        "error: unresolved link to `Supersession::views`",
        &format!("  --> crates/orbit-engine/src/executor/automation/ci/pending.rs:{line}:9"),
    )
}

/// Two consecutive completed red runs of Orbit's CI, whose fmt, clippy, doc
/// and tests all run in one job and step, and a newer one still queued:
/// agent-main on 2026-10-07, where a `cargo doc` failure reproduced on every
/// completed run and the sweep held each one behind the next queued push for
/// 50 minutes. Each run's failed-step log is scripted.
fn consecutive_red_runs(second_failed_step: &str, older_log: &str, newer_log: &str) -> FakeQueries {
    let failed_jobs = |job_id: u64, step: &str| {
        json!([{
            "job_id": job_id,
            "name": CI_JOB,
            "status": "completed",
            "conclusion": "failure",
            "failed_steps": [{"name": step, "conclusion": "failure"}],
        }])
    };
    FakeQueries::authenticated()
        .with_head("topic", LATER)
        .with_runs(vec![vec![
            run(202, "CI", LATER, "queued", None, "2026-10-07T02:50:00Z"),
            completed_at(
                run(
                    201,
                    "CI",
                    REPAIRED,
                    "completed",
                    Some("failure"),
                    "2026-10-07T02:20:00Z",
                ),
                "2026-10-07T02:55:00Z",
            ),
            completed_at(
                run(
                    200,
                    "CI",
                    FAILING,
                    "completed",
                    Some("failure"),
                    "2026-10-07T02:10:00Z",
                ),
                RED_COMPLETED_AT,
            ),
        ]])
        .with_ancestor(FAILING, REPAIRED)
        .with_ancestor(REPAIRED, LATER)
        .with_ancestor(FAILING, LATER)
        .with_failed_jobs(200, failed_jobs(9200, CI_STEP))
        .with_failed_jobs(201, failed_jobs(9201, second_failed_step))
        .with_log(9200, older_log)
        .with_log(9201, newer_log)
}

#[test]
fn red_run_that_reproduced_on_the_previous_completed_run_is_not_held() {
    // The same broken link, moved down the file by the commit in between.
    let queries = consecutive_red_runs(
        CI_STEP,
        &doc_link_log("2026-10-07T02:44:00.0000000Z", 52),
        &doc_link_log("2026-10-07T02:54:00.0000000Z", 57),
    );

    // One minute after the newest red run completed, well inside the window.
    let evidence = collect_as_of(&queries, &input(), "2026-10-07T02:56:00Z");

    assert!(run_ids(&evidence, "pending_supersession").is_empty());
    assert_eq!(run_ids(&evidence, "current_failures"), [201]);
    assert_eq!(run_ids(&evidence, "stale_or_superseded"), [200]);
    let reproduced = &evidence["current_failures"][0]["reproduced_on"];
    assert_eq!(reproduced["run_id"], json!(200));
    assert_eq!(reproduced["event_reported_head_sha"], json!(FAILING));
    assert_eq!(
        reproduced["shared_cause"],
        json!({
            "job": CI_JOB,
            "steps": [CI_STEP],
            "normalized_error_signature": "error: unresolved link to `supersession::views`",
        })
    );
    assert_eq!(reproduced["pending_on"]["run_id"], json!(202));
    assert!(
        evidence["current_failures"][0]
            .get("held_past_window")
            .is_none()
    );
    // The older run's log is read once, for the comparison; it is evidence,
    // not a failure to investigate.
    let reads = queries.log_reads.lock().expect("log reads").clone();
    assert_eq!(
        reads.iter().filter(|read| read.1 == 9200).count(),
        1,
        "{reads:?}"
    );
    assert!(reads.iter().any(|read| read.1 == 9201), "{reads:?}");
}

#[test]
fn red_run_that_failed_the_same_step_for_another_cause_stays_held() {
    let clippy = guardrails_log(
        "2026-10-07T02:44:00.0000000Z",
        "error: this `if` has identical blocks",
        "  --> crates/orbit-engine/src/executor/automation/ci/pending.rs:120:5",
    );
    let doc_link = doc_link_log("2026-10-07T02:54:00.0000000Z", 52);
    let no_diagnostic = guardrails_log("2026-10-07T02:54:00.0000000Z", "", "");
    for (older, newer, case) in [
        (clippy.as_str(), doc_link.as_str(), "different signatures"),
        // A step-name fallback names no cause, so it proves nothing.
        (
            no_diagnostic.as_str(),
            no_diagnostic.as_str(),
            "no diagnostic in either log",
        ),
    ] {
        let queries = consecutive_red_runs(CI_STEP, older, newer);

        let evidence = collect_as_of(&queries, &input(), "2026-10-07T02:56:00Z");

        assert!(run_ids(&evidence, "current_failures").is_empty(), "{case}");
        assert_eq!(
            evidence["outcome_hint"],
            json!("no_current_failure"),
            "{case}"
        );
        assert_eq!(run_ids(&evidence, "pending_supersession"), [201], "{case}");
        assert_eq!(
            evidence["pending_supersession"][0]["pending_on"]["run_id"],
            json!(202),
            "{case}"
        );
    }
}

#[test]
fn red_run_that_failed_a_different_step_stays_held_without_reading_logs() {
    let doc_link = doc_link_log("2026-10-07T02:54:00.0000000Z", 52);
    let queries = consecutive_red_runs("cargo test", &doc_link, &doc_link);

    let evidence = collect_as_of(&queries, &input(), "2026-10-07T02:56:00Z");

    assert!(run_ids(&evidence, "current_failures").is_empty());
    assert_eq!(run_ids(&evidence, "pending_supersession"), [201]);
    assert!(queries.log_reads.lock().expect("log reads").is_empty());
}

fn job_entry(job_id: u64, name: &str, step: &str) -> Value {
    json!({
        "job_id": job_id,
        "name": name,
        "status": "completed",
        "conclusion": "failure",
        "failed_steps": [{"name": step, "conclusion": "failure"}],
    })
}

fn job_step_log(job: &str, step: &str, at: &str, diagnostic: &str, location: &str) -> String {
    [
        format!("##[group]Run {step}"),
        "##[endgroup]".to_string(),
        diagnostic.to_string(),
        location.to_string(),
        "##[error]Process completed with exit code 101.".to_string(),
    ]
    .into_iter()
    .map(|line| format!("{job}\t{step}\t{at} {line}\n"))
    .collect()
}

#[cfg(all(unix, feature = "test-support"))]
#[test]
fn partially_reproduced_cancelled_run_separates_concurrency_cancellation_from_pending() {
    use std::os::unix::fs::PermissionsExt;

    const MARKER: &str = "ORBIT_CI_PENDING_CHILD";
    let test = concat!(
        module_path!(),
        "::partially_reproduced_cancelled_run_separates_concurrency_cancellation_from_pending"
    );
    let test = test.split_once("::").expect("qualified test").1;
    if std::env::var(MARKER).as_deref() != Ok(test) {
        let root = tempfile::tempdir().expect("fixture root");
        let bin = root.path().join("bin");
        std::fs::create_dir(&bin).expect("fixture bin");
        for (name, script) in [
            (
                "git",
                r#"#!/bin/sh
while [ "${1:-}" = "-c" ]; do shift 2; done
case "$1" in
  ls-remote) printf 'cccccccccccccccccccccccccccccccccccccccc\trefs/heads/topic\n' ;;
  cat-file|merge-base) exit 0 ;;
  *) exit 2 ;;
esac
"#,
            ),
            (
                "gh",
                r#"#!/bin/sh
case "$1 ${2:-}" in
  "auth status") exit 0 ;;
  "repo view") echo '{"name":"orbit","nameWithOwner":"acme/orbit",
"defaultBranchRef":{"name":"topic"}}' ;;
  "pr list") echo '[]' ;;
  "run list") cat runs.json ;;
  "run view")
    case "$*" in
      *--log*) cat log.txt ;;
      *) cat "view-$3.json" ;;
    esac ;;
  "api --method")
    case "$*" in
      *annotations*) echo '[{"message":
"Canceling since a higher priority waiting request exists"}]' ;;
      *) echo '{"jobs":[]}' ;;
    esac ;;
  *) exit 2 ;;
esac
"#,
            ),
        ] {
            let path = bin.join(name);
            std::fs::write(&path, script).expect("fixture executable");
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
                .expect("fixture permissions");
        }
        let mut paths = vec![bin];
        paths.extend(std::env::split_paths(
            &std::env::var_os("PATH").unwrap_or_default(),
        ));
        let mut child = std::process::Command::new(std::env::current_exe().expect("test binary"));
        orbit_common::test_env::clear_inherited_authority(|key| {
            child.env_remove(key);
        });
        child
            .args(["--exact", test, "--nocapture", "--test-threads=1"])
            .env(MARKER, test)
            .env("PATH", std::env::join_paths(paths).expect("fixture PATH"))
            .env("HOME", root.path())
            .env("USERPROFILE", root.path())
            .current_dir(root.path());
        let output = orbit_common::test_env::run_child_test(&mut child, test, root.path());
        orbit_common::test_env::assert_child_test_passed(
            test,
            output.status,
            output.stdout,
            output.stderr,
        );
        return;
    }

    struct Host;
    crate::impl_test_host! { impl HostEnvironment for Host {} }
    crate::impl_test_host! { impl RuntimeHostRunSettings for Host {} }
    crate::impl_test_host! { impl RunLifecycle for Host {} }
    crate::impl_test_host! { impl RuntimeHostProcessEnvironment for Host {} }

    let now = Utc::now();
    let time = |minutes| (now - chrono::Duration::minutes(minutes)).to_rfc3339();
    let run = |id, sha, status, conclusion, created, updated| {
        json!({
            "databaseId": id, "workflowName": "CI", "status": status,
            "conclusion": conclusion, "event": "push", "headBranch": "topic",
            "headSha": sha, "createdAt": created, "updatedAt": updated,
            "url": format!("https://github.com/acme/orbit/actions/runs/{id}"),
        })
    };
    let newest = run(202, LATER, "in_progress", None::<&str>, time(2), time(1));
    let held = run(
        201,
        REPAIRED,
        "completed",
        Some("cancelled"),
        time(10),
        time(3),
    );
    let previous = run(
        200,
        FAILING,
        "completed",
        Some("failure"),
        time(20),
        time(15),
    );
    std::fs::write("runs.json", json!([newest, held, previous]).to_string()).expect("runs");
    let job = |id, name, conclusion, step| {
        json!({
            "databaseId": id, "name": name, "status": "completed", "conclusion": conclusion,
            "steps": [{"name": step, "status": "completed", "conclusion": "failure"}],
        })
    };
    let mut held_view = held;
    held_view["jobs"] = json!([
        job(9201, "reproduced", "failure", "check"),
        job(9202, "unrelated", "failure", "test"),
        job(9203, "cancelled", "cancelled", "interrupted"),
    ]);
    let mut previous_view = previous;
    previous_view["jobs"] = json!([job(9200, "reproduced", "failure", "check")]);
    for (id, view) in [(201, held_view), (200, previous_view)] {
        std::fs::write(format!("view-{id}.json"), view.to_string()).expect("view");
    }
    std::fs::write(
        "view-202.json",
        json!({"databaseId":202,"jobs":[]}).to_string(),
    )
    .expect("view");
    let log = job_step_log(
        "reproduced",
        "check",
        "2026-10-07T02:54:00Z",
        "error: broken",
        "src/lib.rs:1",
    );
    std::fs::write(
        "log.txt",
        format!("{log}HEAD is now at {REPAIRED} workflow checkout\n"),
    )
    .expect("log");
    let input = json!({
        "integration_branch": "topic",
        "workspace_path": std::env::current_dir().expect("cwd"),
    });
    let output = crate::executor::automation::ci::collect_ci_evidence(&Host, &input)
        .expect("collect action");
    let evidence = &output["ci_evidence"];
    for (section, expected) in [
        ("current_failures", 9201),
        ("pending_supersession", 9202),
        ("inconclusive", 9203),
    ] {
        let entries: Vec<_> = evidence[section]
            .as_array()
            .expect("section")
            .iter()
            .filter(|entry| entry["run_id"] == json!(201))
            .collect();
        assert_eq!(entries.len(), 1, "{section}: {evidence:#}");
        assert_eq!(
            entries[0]["job_id"],
            json!(expected),
            "{section}: {evidence:#}"
        );
    }
    assert_eq!(
        evidence["inconclusive"][0]["inconclusive_reason"],
        json!("concurrency_cancelled")
    );
}

#[test]
fn multi_job_run_keeps_only_reproduced_job_current_and_holds_unrelated_job() {
    const CLIPPY_JOB: &str = "macOS Clippy (informational)";
    const CLIPPY_STEP: &str = "Run clippy";
    const SANDBOX_JOB: &str = "macOS Sandbox";
    const SANDBOX_STEP: &str = "Install uv";

    let clippy_older = job_step_log(
        CLIPPY_JOB,
        CLIPPY_STEP,
        "2026-10-07T02:44:00.0000000Z",
        "error: this `if` has identical blocks",
        "  --> crates/orbit-engine/src/executor/automation/ci/pending.rs:120:5",
    );
    let clippy_newer = job_step_log(
        CLIPPY_JOB,
        CLIPPY_STEP,
        "2026-10-07T02:54:00.0000000Z",
        "error: this `if` has identical blocks",
        "  --> crates/orbit-engine/src/executor/automation/ci/pending.rs:125:5",
    );
    let sandbox_404 = job_step_log(
        SANDBOX_JOB,
        SANDBOX_STEP,
        "2026-10-07T02:44:00.0000000Z",
        "error: curl: (22) The requested URL returned error: 404",
        "  --> scripts/ci/install-uv.sh:12:1",
    );
    let sandbox_503 = job_step_log(
        SANDBOX_JOB,
        SANDBOX_STEP,
        "2026-10-07T02:54:00.0000000Z",
        "error: curl: (503) Service Unavailable",
        "  --> scripts/ci/install-uv.sh:12:1",
    );

    for (case, previous_jobs, expect_sandbox_repro_read) in [
        (
            "unrelated job did not fail on previous run",
            json!([job_entry(9200, CLIPPY_JOB, CLIPPY_STEP)]),
            false,
        ),
        (
            "unrelated job failed same step with different signature on previous run",
            json!([
                job_entry(9200, CLIPPY_JOB, CLIPPY_STEP),
                job_entry(9203, SANDBOX_JOB, SANDBOX_STEP),
            ]),
            true,
        ),
    ] {
        let queries = FakeQueries::authenticated()
            .with_head("topic", LATER)
            .with_runs(vec![vec![
                run(
                    202,
                    "macOS Platform",
                    LATER,
                    "in_progress",
                    None,
                    "2026-10-07T02:50:00Z",
                ),
                completed_at(
                    run(
                        201,
                        "macOS Platform",
                        REPAIRED,
                        "completed",
                        Some("failure"),
                        "2026-10-07T02:20:00Z",
                    ),
                    "2026-10-07T02:55:00Z",
                ),
                completed_at(
                    run(
                        200,
                        "macOS Platform",
                        FAILING,
                        "completed",
                        Some("failure"),
                        "2026-10-07T02:10:00Z",
                    ),
                    RED_COMPLETED_AT,
                ),
            ]])
            .with_ancestor(FAILING, REPAIRED)
            .with_ancestor(REPAIRED, LATER)
            .with_ancestor(FAILING, LATER)
            .with_failed_jobs(200, previous_jobs)
            .with_failed_jobs(
                201,
                json!([
                    job_entry(9201, CLIPPY_JOB, CLIPPY_STEP),
                    job_entry(9202, SANDBOX_JOB, SANDBOX_STEP),
                ]),
            )
            .with_log(9200, &clippy_older)
            .with_log(9201, &clippy_newer)
            .with_scoped_log(
                9201,
                LogScope::All,
                &format!("HEAD is now at {REPAIRED} workflow checkout\n"),
            )
            .with_log(9202, &sandbox_503)
            .with_log(9203, &sandbox_404);

        let evidence = collect_as_of(&queries, &input(), "2026-10-07T02:56:00Z");

        assert_eq!(
            evidence["outcome_hint"],
            json!("current_failures"),
            "{case}"
        );
        let current = evidence["current_failures"]
            .as_array()
            .expect("current_failures");
        assert_eq!(current.len(), 1, "{case}: {evidence:#}");
        assert_eq!(current[0]["run_id"], json!(201), "{case}");
        assert_eq!(current[0]["job_id"], json!(9201), "{case}");
        assert_eq!(
            current[0]["failed_jobs"][0]["name"],
            json!(CLIPPY_JOB),
            "{case}"
        );
        assert_eq!(current[0]["reproduced_on"]["run_id"], json!(200), "{case}");
        assert_eq!(
            current[0]["reproduced_on"]["shared_cause"],
            json!({
                "job": CLIPPY_JOB,
                "steps": [CLIPPY_STEP],
                "normalized_error_signature": "error: this `if` has identical blocks",
            }),
            "{case}"
        );
        assert_eq!(
            current[0]["reproduced_on"]["pending_on"]["run_id"],
            json!(202),
            "{case}"
        );

        let pending = evidence["pending_supersession"]
            .as_array()
            .expect("pending_supersession");
        assert_eq!(pending.len(), 1, "{case}: {evidence:#}");
        assert_eq!(pending[0]["run_id"], json!(201), "{case}");
        assert_eq!(pending[0]["job_id"], json!(9202), "{case}");
        assert_eq!(
            pending[0]["failed_jobs"][0]["name"],
            json!(SANDBOX_JOB),
            "{case}"
        );
        assert_eq!(pending[0]["pending_on"]["run_id"], json!(202), "{case}");
        assert_eq!(
            pending[0]["reason"],
            json!("newer_descendant_run_in_flight"),
            "{case}"
        );
        assert!(pending[0].get("reproduced_on").is_none(), "{case}");

        let reads = queries.log_reads.lock().expect("log reads").clone();
        if expect_sandbox_repro_read {
            assert_eq!(
                reads.iter().filter(|read| read.1 == 9202).count(),
                1,
                "{case}: job B should only be read once during reproduction check: {reads:?}"
            );
            assert!(
                reads
                    .iter()
                    .all(|read| !(read.1 == 9202 && read.2 == LogScope::All)),
                "{case}: job B must not be investigated for checkout evidence: {reads:?}"
            );
        } else {
            assert!(
                reads.iter().all(|read| read.1 != 9202),
                "{case}: job B must not be investigated or read: {reads:?}"
            );
        }
    }
}

#[test]
fn multi_job_run_with_two_independently_reproduced_jobs_records_each_shared_cause() {
    const JOB_A: &str = "macOS Clippy (informational)";
    const STEP_A: &str = "Run clippy";
    const JOB_B: &str = "macOS Sandbox";
    const STEP_B: &str = "Run sandbox tests";

    let older_a = job_step_log(
        JOB_A,
        STEP_A,
        "2026-10-07T02:44:00.0000000Z",
        "error: this `if` has identical blocks",
        "  --> crates/orbit-engine/src/executor/automation/ci/pending.rs:120:5",
    );
    let newer_a = job_step_log(
        JOB_A,
        STEP_A,
        "2026-10-07T02:54:00.0000000Z",
        "error: this `if` has identical blocks",
        "  --> crates/orbit-engine/src/executor/automation/ci/pending.rs:125:5",
    );
    let older_b = job_step_log(
        JOB_B,
        STEP_B,
        "2026-10-07T02:44:00.0000000Z",
        "error: test `sandbox_isolation` failed",
        "  --> crates/orbit-core/tests/sandbox.rs:42:9",
    );
    let newer_b = job_step_log(
        JOB_B,
        STEP_B,
        "2026-10-07T02:54:00.0000000Z",
        "error: test `sandbox_isolation` failed",
        "  --> crates/orbit-core/tests/sandbox.rs:48:9",
    );

    let queries = FakeQueries::authenticated()
        .with_head("topic", LATER)
        .with_runs(vec![vec![
            run(
                202,
                "macOS Platform",
                LATER,
                "queued",
                None,
                "2026-10-07T02:50:00Z",
            ),
            completed_at(
                run(
                    201,
                    "macOS Platform",
                    REPAIRED,
                    "completed",
                    Some("failure"),
                    "2026-10-07T02:20:00Z",
                ),
                "2026-10-07T02:55:00Z",
            ),
            completed_at(
                run(
                    200,
                    "macOS Platform",
                    FAILING,
                    "completed",
                    Some("failure"),
                    "2026-10-07T02:10:00Z",
                ),
                RED_COMPLETED_AT,
            ),
        ]])
        .with_ancestor(FAILING, REPAIRED)
        .with_ancestor(REPAIRED, LATER)
        .with_ancestor(FAILING, LATER)
        .with_failed_jobs(
            200,
            json!([
                job_entry(9200, JOB_A, STEP_A),
                job_entry(9201, JOB_B, STEP_B),
            ]),
        )
        .with_failed_jobs(
            201,
            json!([
                job_entry(9202, JOB_A, STEP_A),
                job_entry(9203, JOB_B, STEP_B),
            ]),
        )
        .with_log(9200, &older_a)
        .with_log(9201, &older_b)
        .with_log(9202, &newer_a)
        .with_log(9203, &newer_b);

    let evidence = collect_as_of(&queries, &input(), "2026-10-07T02:56:00Z");

    assert!(run_ids(&evidence, "pending_supersession").is_empty());
    let current = evidence["current_failures"]
        .as_array()
        .expect("current_failures");
    assert_eq!(current.len(), 2, "{evidence:#}");
    let finding_a = current
        .iter()
        .find(|entry| entry["job_id"] == json!(9202))
        .expect("job A finding");
    let finding_b = current
        .iter()
        .find(|entry| entry["job_id"] == json!(9203))
        .expect("job B finding");
    assert_eq!(finding_a["reproduced_on"]["run_id"], json!(200));
    assert_eq!(
        finding_a["reproduced_on"]["shared_cause"],
        json!({
            "job": JOB_A,
            "steps": [STEP_A],
            "normalized_error_signature": "error: this `if` has identical blocks",
        })
    );
    assert_eq!(
        finding_a["reproduced_on"]["pending_on"]["run_id"],
        json!(202)
    );
    assert_eq!(finding_b["reproduced_on"]["run_id"], json!(200));
    assert_eq!(
        finding_b["reproduced_on"]["shared_cause"],
        json!({
            "job": JOB_B,
            "steps": [STEP_B],
            "normalized_error_signature": "error: test `sandbox_isolation` failed",
        })
    );
    assert_eq!(
        finding_b["reproduced_on"]["pending_on"]["run_id"],
        json!(202)
    );
}

#[test]
fn multi_job_reproduction_respects_log_read_budget_and_holds_uncompared_jobs() {
    let mut prev_jobs = Vec::new();
    let mut held_jobs = Vec::new();
    let mut queries = FakeQueries::authenticated()
        .with_head("topic", LATER)
        .with_runs(vec![vec![
            run(202, "CI", LATER, "queued", None, "2026-10-07T02:50:00Z"),
            completed_at(
                run(
                    201,
                    "CI",
                    REPAIRED,
                    "completed",
                    Some("failure"),
                    "2026-10-07T02:20:00Z",
                ),
                "2026-10-07T02:55:00Z",
            ),
            completed_at(
                run(
                    200,
                    "CI",
                    FAILING,
                    "completed",
                    Some("failure"),
                    "2026-10-07T02:10:00Z",
                ),
                RED_COMPLETED_AT,
            ),
        ]])
        .with_ancestor(FAILING, REPAIRED)
        .with_ancestor(REPAIRED, LATER)
        .with_ancestor(FAILING, LATER);

    for idx in 1..=4u64 {
        let job_name = format!("job-{idx}");
        let step_name = format!("step-{idx}");
        let prev_job_id = 9100 + idx;
        let held_job_id = 9200 + idx;
        prev_jobs.push(job_entry(prev_job_id, &job_name, &step_name));
        held_jobs.push(job_entry(held_job_id, &job_name, &step_name));
        let log_old = job_step_log(
            &job_name,
            &step_name,
            "2026-10-07T02:44:00.0000000Z",
            &format!("error: failure in shard {idx}"),
            &format!("  --> src/lib.rs:{idx}0:1"),
        );
        let log_new = job_step_log(
            &job_name,
            &step_name,
            "2026-10-07T02:54:00.0000000Z",
            &format!("error: failure in shard {idx}"),
            &format!("  --> src/lib.rs:{idx}5:1"),
        );
        queries = queries
            .with_log(prev_job_id, &log_old)
            .with_log(held_job_id, &log_new);
    }
    queries = queries
        .with_failed_jobs(200, json!(prev_jobs))
        .with_failed_jobs(201, json!(held_jobs));

    let evidence = collect_as_of(&queries, &input(), "2026-10-07T02:56:00Z");

    let current_job_ids: Vec<u64> = evidence["current_failures"]
        .as_array()
        .expect("current_failures")
        .iter()
        .filter_map(|entry| entry["job_id"].as_u64())
        .collect();
    assert_eq!(current_job_ids, [9201, 9202, 9203], "{evidence:#}");
    let pending_job_ids: Vec<u64> = evidence["pending_supersession"]
        .as_array()
        .expect("pending_supersession")
        .iter()
        .filter_map(|entry| entry["job_id"].as_u64())
        .collect();
    assert_eq!(pending_job_ids, [9204], "{evidence:#}");
    assert!(
        evidence["truncation"]["notes"]
            .as_array()
            .expect("notes")
            .iter()
            .filter_map(Value::as_str)
            .any(|note| note.contains("6 failed-step logs")),
        "{evidence:#}"
    );
}
