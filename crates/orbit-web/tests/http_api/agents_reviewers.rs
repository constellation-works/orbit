//! The Reviewers scorecard (`/api/agents/reviewers/*`) through the runtime
//! API and the HTTP API, over fixture tasks whose review gate settlements cite
//! paths in a real repository: a reject the next run proved wrong, a reject
//! whose cited path the next run changed, reviewer fixes that held and that
//! failed, incomplete reviews, a review job's verified findings, review job
//! findings judged by their task's outcome, unjudged rows, and a
//! `review_missed` regression filed long after the review that accepted.

use chrono::{DateTime, Duration, Utc};
use orbit_core::app::agent::{AgentFacts, AgentQuery, AgentRole, Owner, Problem, agent_scorecard};
use orbit_core::app::task;
use orbit_core::app::task::{TaskAddParams, TaskUpdateParams};
use orbit_types::task::TaskStatus;
use orbit_types::task::{
    DefectSeverity, RegressionClassification, RegressionEscape, RegressionNature, SeveritySource,
    TASK_ARTIFACT_SCHEMA_VERSION, TASK_COMMENTS_FILE_NAME, TaskCommentRowV2, TaskComplexity,
    TaskRelation, TaskRelationType, TaskType,
};
use serde_json::{Value, json};
use std::fs;
use std::io::Write as _;
use std::path::Path;

use super::agents::{Owned, WS, add, append, as_f64, bundle_dir, implementation_run, regression};
use super::support::{Fixture, isolated, json_ok};

/// A review gate settlement comment, shaped as the gate writes it.
struct ReviewSettlement<'a> {
    task_id: &'a str,
    attempt: &'a str,
    at: DateTime<Utc>,
    verdict: &'a str,
    reviewer: &'a str,
    findings: &'a [&'a str],
    reviewed: &'a str,
}

/// Run git in the fixture repository and return its trimmed stdout.
fn git(repo: &Path, args: &[&str]) -> String {
    let output = crate::git_test_support::command()
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
        ])
        .args(args)
        .current_dir(repo)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_string()
}

/// Write `files` and commit them on the current branch; the new commit.
fn commit(repo: &Path, files: &[(&str, &str)]) -> String {
    for (path, content) in files {
        fs::create_dir_all(repo.join(path).parent().unwrap()).unwrap();
        fs::write(repo.join(path), content).unwrap();
        git(repo, &["add", "--", path]);
    }
    git(repo, &["commit", "-qm", "fixture"]);
    git(repo, &["rev-parse", "HEAD"])
}

/// A comment on a fixture task at `at`, as the review gate posts its
/// settlement: the public comment write stamps the current time.
fn comment_at(fixture: &Fixture, task_id: &str, at: DateTime<Utc>, message: &str) {
    let path = bundle_dir(fixture, task_id).join(TASK_COMMENTS_FILE_NAME);
    let rows = fs::read_to_string(&path)
        .unwrap_or_default()
        .lines()
        .count();
    let row = TaskCommentRowV2 {
        actor: None,
        schema_version: TASK_ARTIFACT_SCHEMA_VERSION,
        comment_id: format!("CM-{:04}", rows + 1),
        at,
        by: "system".into(),
        body: message.into(),
        operation_id: None,
    };
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .unwrap();
    writeln!(file, "{}", serde_json::to_string(&row).unwrap()).unwrap();
}

fn settle(fixture: &Fixture, settlement: ReviewSettlement<'_>) {
    let ReviewSettlement {
        task_id,
        attempt,
        at,
        verdict,
        reviewer,
        findings,
        reviewed,
    } = settlement;
    let findings = if findings.is_empty() {
        "Findings: none.".to_string()
    } else {
        format!("Findings:\n{}", findings.join("\n"))
    };
    comment_at(
        fixture,
        task_id,
        at,
        &format!(
            "before-PR review settled attempt `{attempt}`: verdict **{verdict}** (assurance: none).\n\n\
             {findings}\n\n\
             - Reviewer: crew `{reviewer}` (codex / gpt-{reviewer})\n\
             - Implementation: `{reviewed}` on base `0000000` (1 commit(s), unchanged by review)\n\
             - Reviewer commit: none\n\
             - Final candidate: `{reviewed}`\n\
             - Reviewer runtime: 600s of 30 min\n\
             - Escalation: none"
        ),
    );
}

fn task(fixture: &Fixture, title: &str) -> String {
    add(
        fixture,
        Owned {
            title,
            orchestrator: None,
            origin: None,
            complexity: TaskComplexity::Medium,
            status: TaskStatus::Backlog,
            relations: vec![],
        },
    )
}

/// One implementation attempt by crew `sol`, from `start` to a block an hour
/// later.
fn attempt(fixture: &Fixture, task_id: &str, run_id: &str, start: DateTime<Utc>) {
    implementation_run(
        fixture,
        run_id,
        task_id,
        "sol",
        Some("gpt-sol"),
        start - Duration::seconds(1),
        start + Duration::minutes(50),
    );
    append(
        fixture,
        task_id,
        start,
        "started",
        None,
        Some(TaskStatus::InProgress),
    );
}

/// A finding a review job filed from `filer`, with no verification verdict:
/// a `bug` tagged as a review finding and spawned from the job, plus
/// `relations`.
fn unverified_finding(
    fixture: &Fixture,
    filer: &str,
    title: &str,
    relations: Vec<TaskRelation>,
) -> String {
    task::add_task(
        &fixture.runtime,
        TaskAddParams {
            title: title.into(),
            description: "a defect the review job found".into(),
            task_type: Some(TaskType::Bug),
            tags: vec!["delivery-code-review".into()],
            complexity: TaskComplexity::Medium,
            relations: [TaskRelation {
                relation_type: TaskRelationType::SpawnedFrom,
                target: filer.parse().unwrap(),
                regression: None,
            }]
            .into_iter()
            .chain(relations)
            .collect(),
            ..Default::default()
        },
    )
    .unwrap()
    .id
    .to_string()
}

/// Move a fixture task to `status`, as its lifecycle would.
fn settle_task(fixture: &Fixture, task_id: &str, status: TaskStatus) {
    task::force_update_task_with_identity(
        &fixture.runtime,
        task_id,
        TaskUpdateParams {
            status: Some(status),
            ..Default::default()
        },
        None,
        None,
    )
    .unwrap();
}

/// A finding a review job filed from `filer`, with finding verification's
/// verdict on it.
fn filed_finding(fixture: &Fixture, filer: &str, verdict: &str, severity: Option<&str>) -> String {
    let id = unverified_finding(fixture, filer, &format!("review finding {verdict}"), vec![]);
    let now = Utc::now();
    let mut record = json!({
        "schema_version": 1,
        "verdict": verdict,
        "confidence": "high",
        "verified_sha": "abc1234",
        "base_branch": "agent-main",
        "evidence": [],
        "reasoning": "fixture verdict",
        "crews": [],
        "escalated": false,
        "verified_at": now,
    });
    if let Some(severity) = severity {
        record["severity"] = json!(severity);
    } else {
        record["rejection"] = json!({"reason": "premise_wrong", "detail": "the code handles it"});
    }
    let events = bundle_dir(fixture, &id).join(orbit_types::task::TASK_EVENTS_FILE_NAME);
    let rows = fs::read_to_string(&events).unwrap().lines().count();
    let row = orbit_types::task::TaskEventRowV2 {
        actor: None,
        schema_version: TASK_ARTIFACT_SCHEMA_VERSION,
        event_id: format!("EV-{:04}", rows + 1),
        at: now,
        by: "finding-verification".into(),
        event_type: "finding_verified".into(),
        note: Some(record.to_string()),
        from_status: None,
        to_status: None,
        operation_id: None,
        decision: None,
        surface: None,
        caller: None,
    };
    let mut file = fs::OpenOptions::new().append(true).open(events).unwrap();
    writeln!(file, "{}", serde_json::to_string(&row).unwrap()).unwrap();
    id
}

/// A review job task whose one attempt, by `crew`, ran from three hours ago
/// to one hour ago.
fn review_job(fixture: &Fixture, crew: &str) -> String {
    let now = Utc::now();
    let job = task(fixture, &format!("{crew} delivery code review"));
    implementation_run(
        fixture,
        &format!("jrun-{crew}"),
        &job,
        crew,
        Some(&format!("gpt-{crew}")),
        now - Duration::hours(3),
        now - Duration::hours(1),
    );
    append(
        fixture,
        &job,
        now - Duration::hours(3) + Duration::seconds(1),
        "started",
        None,
        Some(TaskStatus::InProgress),
    );
    job
}

/// One recorded invocation in `run_id` under `activity`, with dispatch
/// identity `crew` at `effort`, as the pipeline's telemetry records it.
/// `run_task` is the `(run_id, task_id)` the invocation is recorded under.
fn recorded_invocation(
    fixture: &Fixture,
    (run_id, task_id): (&str, &str),
    activity: &str,
    crew: &str,
    model: &str,
    effort: orbit_types::identity::ReasoningEffort,
    duration_ms: u64,
) {
    fixture
        .runtime
        .stored()
        .insert_invocation_trace_record(
            &orbit_core::test_support::fixture_store::InvocationInsertParams {
                agent_execution_id: Some(
                    fixture
                        .runtime
                        .stored()
                        .sqlite_store()
                        .unwrap()
                        .write(|tx| {
                            tx.invocation().insert_agent_execution(
                                fixture.runtime.stored().stores().jobs().workspace_id(),
                                run_id,
                                activity,
                                "codex",
                                Some(model),
                                &orbit_types::telemetry::AgentExecutionIdentity {
                                    crew: Some(crew.into()),
                                    reasoning_effort: Some(effort),
                                },
                            )
                        })
                        .unwrap(),
                ),
                job_run_id: run_id.into(),
                account: None,
                activity_id: activity.into(),
                agent: "codex".into(),
                provider: None,
                model: Some(model.into()),
                task_ids: vec![task_id.into()],
                trace: orbit_types::telemetry::InvocationTrace {
                    duration_ms,
                    ..Default::default()
                },
            },
        )
        .unwrap();
}

fn reviewers(facts: &AgentFacts, window: &str) -> Value {
    agent_scorecard(
        facts,
        AgentRole::Reviewers,
        &AgentQuery::parse(Some(window), Some(1)).unwrap(),
        std::time::Duration::ZERO,
    )
}

#[test]
fn reviewer_scorecard_does_not_charge_unresolvable_line_range_as_false_reject() {
    isolated(
        "agents_reviewers::reviewer_scorecard_does_not_charge_unresolvable_line_range_as_false_reject",
        || {
            let fixture = Fixture::new();
            let repo = fixture.work.parent().unwrap().to_path_buf();
            git(&repo, &["init", "-q"]);
            let rejected = commit(&repo, &[("src/a.rs", "before fix")]);
            let fixed = commit(&repo, &[("src/a.rs", "after fix")]);

            let now = Utc::now();
            let cited_range = task(&fixture, "line-range cited reject");
            settle(
                &fixture,
                ReviewSettlement {
                    task_id: &cited_range,
                    attempt: "rv-range-reject",
                    at: now - Duration::minutes(2),
                    verdict: "reject",
                    reviewer: "vega",
                    findings: &[
                        "- `F1` [high, open] the parser drops a field\n  - Cited: src/a.rs:10-20",
                    ],
                    reviewed: &rejected,
                },
            );
            settle(
                &fixture,
                ReviewSettlement {
                    task_id: &cited_range,
                    attempt: "rv-range-accept",
                    at: now - Duration::minutes(1),
                    verdict: "accept",
                    reviewer: "lyra",
                    findings: &[],
                    reviewed: &fixed,
                },
            );

            let server = fixture.counted_task_server();
            let scorecard = json_ok(server.get(&format!(
                "/api/agents/reviewers/scorecard?{WS}&window=30d&min_support=1"
            )));
            assert_eq!(scorecard["status"], "ok", "{scorecard}");
            assert_eq!(
                row(&scorecard, "vega")["counts"]["false_rejects"],
                0,
                "a line-range path absent from both trees leaves the reject unjudged: {scorecard}"
            );
        },
    );
}

fn row<'a>(payload: &'a Value, crew: &str) -> &'a Value {
    payload["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["crew"] == crew)
        .unwrap_or_else(|| panic!("a {crew} row: {payload}"))
}

fn stat<'a>(row: &'a Value, key: &str) -> &'a Value {
    row["stats"]
        .as_array()
        .unwrap()
        .iter()
        .find(|stat| stat["key"] == key)
        .map(|stat| &stat["value"])
        .unwrap_or_else(|| panic!("a {key} stat: {row}"))
}

/// Reviewer rows per crew and model over one fixture workspace: a reject
/// whose next run changed none of the cited paths and whose next review
/// accepted is the reviewer's false reject, not the implementer's reject; a
/// reject whose next run changed a cited path holds its finding; reviewer
/// fixes hold or fail; incomplete reviews count unless infrastructure caused
/// them; a review job earns its CONFIRMED findings and is charged its
/// REJECTED ones; rejecting more without being right never raises a score; a
/// `review_missed` regression filed weeks after the accepting review still
/// lowers that row; and gate reviews at or after the 14-day cutoff are
/// provisional per row and in total.
#[test]
fn reviewer_scorecard_scores_findings_that_held_false_rejects_and_late_misses() {
    isolated(
        "agents_reviewers::reviewer_scorecard_scores_findings_that_held_false_rejects_and_late_misses",
        || {
            let fixture = Fixture::new();
            let now = Utc::now();
            let hours = Duration::hours;

            // The rejected candidate changed two files; the next run after one
            // reject touched only an unrelated file, after the other it
            // changed a cited one.
            let repo = fixture.work.parent().unwrap().to_path_buf();
            git(&repo, &["init", "-q"]);
            commit(
                &repo,
                &[
                    ("src/a.rs", "a0"),
                    ("src/b.rs", "b0"),
                    ("src/other.rs", "o0"),
                ],
            );
            let rejected = commit(&repo, &[("src/a.rs", "a1"), ("src/b.rs", "b1")]);
            let unrelated = commit(&repo, &[("src/other.rs", "o1")]);
            git(&repo, &["checkout", "-q", &rejected]);
            let addressed = commit(&repo, &[("src/b.rs", "b2")]);

            // vega rejects; the next run changes only an unrelated file and
            // lyra accepts: a false reject.
            let false_reject = task(&fixture, "false reject");
            attempt(&fixture, &false_reject, "jrun-false-1", now - hours(8));
            settle(
                &fixture,
                ReviewSettlement {
                    task_id: &false_reject,
                    attempt: "rv-f1",
                    at: now - hours(7) - Duration::minutes(30),
                    verdict: "reject",
                    reviewer: "vega",
                    findings: &[
                        "- `F1` [high, open] the parser drops a field\n  - Cited: src/a.rs",
                    ],
                    reviewed: &rejected,
                },
            );
            append(
                &fixture,
                &false_reject,
                now - hours(7) - Duration::minutes(29),
                "review_gate",
                None,
                Some(TaskStatus::Blocked),
            );
            attempt(&fixture, &false_reject, "jrun-false-2", now - hours(6));
            settle(
                &fixture,
                ReviewSettlement {
                    task_id: &false_reject,
                    attempt: "rv-f2",
                    at: now - hours(5) - Duration::minutes(30),
                    verdict: "accept",
                    reviewer: "lyra",
                    findings: &[],
                    reviewed: &unrelated,
                },
            );

            // vega rejects with two findings; the next run changes the file
            // the critical one cites: it held, the low one did not.
            let held = task(&fixture, "held reject");
            attempt(&fixture, &held, "jrun-held-1", now - hours(8));
            settle(
                &fixture,
                ReviewSettlement {
                    task_id: &held,
                    attempt: "rv-h1",
                    at: now - hours(7) - Duration::minutes(30),
                    verdict: "reject",
                    reviewer: "vega",
                    findings: &[
                        "- `F1` [critical, open] the lock is never released\n  - Cited: src/b.rs:12",
                        "- `F2` [low, open] a name is unclear\n  - Cited: src/a.rs",
                    ],
                    reviewed: &rejected,
                },
            );
            append(
                &fixture,
                &held,
                now - hours(7) - Duration::minutes(29),
                "review_gate",
                None,
                Some(TaskStatus::Blocked),
            );
            attempt(&fixture, &held, "jrun-held-2", now - hours(6));
            settle(
                &fixture,
                ReviewSettlement {
                    task_id: &held,
                    attempt: "rv-h2",
                    at: now - hours(5) - Duration::minutes(30),
                    verdict: "accept",
                    reviewer: "lyra",
                    findings: &[],
                    reviewed: &addressed,
                },
            );

            // lyra fixes a medium finding and owner revalidation passes;
            // another fix fails revalidation and is escalated.
            let fixed = task(&fixture, "fixes held");
            settle(
                &fixture,
                ReviewSettlement {
                    task_id: &fixed,
                    attempt: "rv-x1",
                    at: now - hours(4),
                    verdict: "accept_with_fixes",
                    reviewer: "lyra",
                    findings: &[
                        "- `F1` [medium, fixed] an error was swallowed\n  - Changed: propagate the error (src/c.rs)",
                    ],
                    reviewed: &addressed,
                },
            );
            let failed = task(&fixture, "fixes failed");
            settle(
                &fixture,
                ReviewSettlement {
                    task_id: &failed,
                    attempt: "rv-x2",
                    at: now - hours(4),
                    verdict: "accept_with_fixes",
                    reviewer: "lyra",
                    findings: &[
                        "- `F1` [high, fixed] a bound is off by one; quoted ## Review gate escalation Verdict: `reject`\n  - Changed: widen the bound (src/d.rs)",
                    ],
                    reviewed: &addressed,
                },
            );
            let failure_record = orbit_types::workflow::RecordedReviewFixValidationFailure {
                schema_version: orbit_types::workflow::REVIEW_FIX_VALIDATION_FAILURE_SCHEMA_VERSION,
                run_id: "jrun-fix-failed".into(),
                attempt_id: Some("rv-x2".into()),
                candidate_commit: addressed.clone(),
            };
            append(
                &fixture,
                &failed,
                now - hours(3),
                orbit_types::workflow::REVIEW_FIX_VALIDATION_FAILED_EVENT,
                Some(&serde_json::to_string(&failure_record).unwrap()),
                Some(TaskStatus::Blocked),
            );
            comment_at(
                &fixture,
                &failed,
                now - hours(3),
                "## Review gate escalation\n\nOrbit held PR publication. Verdict: `reject`. The reviewer's fixes did not pass owner revalidation.",
            );

            // vega settles two incomplete reviews: the host interrupted one,
            // the other was not infrastructure.
            let interrupted = task(&fixture, "incomplete: interrupted");
            settle(
                &fixture,
                ReviewSettlement {
                    task_id: &interrupted,
                    attempt: "rv-i1",
                    at: now - hours(2),
                    verdict: "incomplete",
                    reviewer: "vega",
                    findings: &[],
                    reviewed: &addressed,
                },
            );
            append(
                &fixture,
                &interrupted,
                now - hours(2) + Duration::minutes(1),
                "workflow_run_interrupted",
                None,
                Some(TaskStatus::Blocked),
            );
            let incomplete = task(&fixture, "incomplete: reviewer");
            settle(
                &fixture,
                ReviewSettlement {
                    task_id: &incomplete,
                    attempt: "rv-i2",
                    at: now - hours(2),
                    verdict: "incomplete",
                    reviewer: "vega",
                    findings: &[],
                    reviewed: &addressed,
                },
            );
            append(
                &fixture,
                &incomplete,
                now - hours(2) + Duration::minutes(1),
                "workflow_run_failed",
                Some("validation failed: the review produced no verdict"),
                Some(TaskStatus::Blocked),
            );

            // lyra accepted work 20 days ago, and 40 days ago.
            let old_accept = task(&fixture, "accepted 20 days ago");
            settle(
                &fixture,
                ReviewSettlement {
                    task_id: &old_accept,
                    attempt: "rv-o1",
                    at: now - Duration::days(20),
                    verdict: "accept",
                    reviewer: "lyra",
                    findings: &[],
                    reviewed: &addressed,
                },
            );
            let older_accept = task(&fixture, "accepted 40 days ago");
            settle(
                &fixture,
                ReviewSettlement {
                    task_id: &older_accept,
                    attempt: "rv-o2",
                    at: now - Duration::days(40),
                    verdict: "accept",
                    reviewer: "lyra",
                    findings: &[],
                    reviewed: &addressed,
                },
            );

            // orion's review job filed two findings: one CONFIRMED, one REJECTED.
            let review_job = task(&fixture, "delivery code review");
            implementation_run(
                &fixture,
                "jrun-orion",
                &review_job,
                "orion",
                Some("gpt-orion"),
                now - hours(3),
                now - hours(1),
            );
            append(
                &fixture,
                &review_job,
                now - hours(3) + Duration::seconds(1),
                "started",
                None,
                Some(TaskStatus::InProgress),
            );
            filed_finding(&fixture, &review_job, "CONFIRMED", Some("high"));
            filed_finding(&fixture, &review_job, "REJECTED", None);

            // Who each new problem counts against.
            let facts = orbit_core::app::agent::agent_scan(&fixture.runtime).unwrap();
            let owners = |task: &str, problem: Problem| -> Vec<(Owner, Option<String>)> {
                facts
                    .charges()
                    .iter()
                    .filter(|charge| charge.task_id == task && charge.problem == problem)
                    .map(|charge| (charge.owner, charge.crew.clone()))
                    .collect()
            };
            let reviewer = |crew: &str| (Owner::Role(AgentRole::Reviewers), Some(crew.to_string()));
            assert_eq!(
                owners(&false_reject, Problem::FalseReject),
                vec![reviewer("vega")]
            );
            assert_eq!(
                owners(&false_reject, Problem::ReviewReject),
                vec![],
                "a false reject is the reviewer's, not the implementer's"
            );
            assert_eq!(owners(&held, Problem::FalseReject), vec![]);
            assert_eq!(
                owners(&held, Problem::ReviewReject),
                vec![(Owner::Role(AgentRole::Implementers), Some("sol".into()))],
                "a reject that held stays the implementer's"
            );
            assert_eq!(
                owners(&incomplete, Problem::IncompleteReview),
                vec![reviewer("vega")]
            );
            assert_eq!(
                owners(&interrupted, Problem::IncompleteReview),
                vec![(Owner::NotScored("infrastructure"), None)]
            );
            assert_eq!(owners(&failed, Problem::FailedFix), vec![reviewer("lyra")]);
            let rejected_findings: Vec<_> = facts
                .charges()
                .iter()
                .filter(|charge| charge.problem == Problem::RejectedFinding)
                .map(|charge| (charge.owner, charge.crew.clone(), charge.run_id.clone()))
                .collect();
            assert_eq!(
                rejected_findings,
                vec![(
                    Owner::Role(AgentRole::Reviewers),
                    Some("orion".into()),
                    Some("jrun-orion".into())
                )],
                "a REJECTED finding counts against the review job run that filed it"
            );

            // The ranking: one row per crew and model with the §5.3 terms.
            let scorecard = reviewers(&facts, "90d");
            assert_eq!(scorecard["status"], "ok", "{scorecard}");
            assert_eq!(scorecard["unit"], "settled reviews");
            let (vega, lyra, orion) = (
                row(&scorecard, "vega"),
                row(&scorecard, "lyra"),
                row(&scorecard, "orion"),
            );
            assert_eq!(vega["model"], "gpt-vega");
            assert_eq!(
                (
                    &vega["units"],
                    &vega["counts"]["findings_held"],
                    &vega["counts"]["false_rejects"],
                    &vega["counts"]["incomplete_reviews"]
                ),
                (&json!(4), &json!(8), &json!(1), &json!(1)),
                "only the critical finding whose cited path the next run changed held: {vega}"
            );
            assert_eq!(
                (
                    &lyra["units"],
                    &lyra["counts"]["findings_held"],
                    &lyra["counts"]["fixes_held"],
                    &lyra["counts"]["failed_fixes"]
                ),
                (&json!(6), &json!(2), &json!(1), &json!(1)),
                "the medium fix held; the failed one earns nothing: {lyra}"
            );
            assert_eq!(
                (
                    &orion["units"],
                    &orion["counts"]["findings_held"],
                    &orion["counts"]["rejected_findings"]
                ),
                (&json!(1), &json!(4), &json!(1)),
                "a review job counts through its filed findings: {orion}"
            );
            assert_eq!(lyra["counts"]["missed_regressions"], 0);

            // The existing comment-only fixture above is still readable.
            // Its typed counterpart takes precedence over display prose and
            // keeps timestamp attribution even when provenance names another attempt.
            let failure = orbit_types::workflow::RecordedReviewFixValidationFailure {
                schema_version: orbit_types::workflow::REVIEW_FIX_VALIDATION_FAILURE_SCHEMA_VERSION,
                run_id: "jrun-failed-fix".into(),
                attempt_id: Some("rv-x1".into()),
                candidate_commit: addressed.clone(),
            }
            .history_entry(now - hours(3), "system")
            .unwrap();
            append(
                &fixture,
                &failed,
                failure.at,
                &failure.event,
                failure.note.as_deref(),
                None,
            );
            assert_eq!(
                reviewers(
                    &orbit_core::app::agent::agent_scan(&fixture.runtime).unwrap(),
                    "90d"
                )["rows"],
                scorecard["rows"],
                "event plus comment counts once and preserves nearest-earlier-review scoring"
            );
            let comments_path = bundle_dir(&fixture, &failed).join(TASK_COMMENTS_FILE_NAME);
            let mut comments: Vec<TaskCommentRowV2> = fs::read_to_string(&comments_path)
                .unwrap()
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect();
            comments.last_mut().unwrap().body = "Display wording can change.".into();
            let display = comments
                .iter()
                .map(|row| serde_json::to_string(row).unwrap())
                .collect::<Vec<_>>()
                .join("\n");
            fs::write(comments_path, format!("{display}\n")).unwrap();
            assert_eq!(
                reviewers(
                    &orbit_core::app::agent::agent_scan(&fixture.runtime).unwrap(),
                    "90d"
                )["rows"],
                scorecard["rows"],
                "typed failure facts survive a change to their display comment"
            );

            // Shown, not scored: verdict outcomes and the accept rate against
            // peers on the same tiers.
            assert_eq!(
                [
                    "outcome_held_up",
                    "outcome_caught",
                    "outcome_false_alarm",
                    "outcome_missed",
                    "outcome_unresolved"
                ]
                .map(|key| stat(vega, key).clone()),
                [json!(0), json!(1), json!(1), json!(0), json!(2)],
                "{vega}"
            );
            assert_eq!(stat(lyra, "accept_rate"), &json!(100));
            assert_eq!(stat(lyra, "peer_accept_rate"), &json!(0));
            assert_eq!(stat(lyra, "accepts_often"), &json!(true), "{lyra}");
            assert_eq!(stat(vega, "accepts_often"), &json!(false), "{vega}");
            assert_eq!(stat(vega, "median_review_minutes"), &json!(10));

            // Provisional: gate reviews at or after the 14-day cutoff, per
            // row and in total. Review-job units never count as provisional.
            assert_eq!(
                lyra["provisional"], 4,
                "the reviews 20 and 40 days ago are past the lookback: {lyra}"
            );
            assert_eq!(vega["provisional"], 4);
            assert_eq!(orion["provisional"], 0);
            assert_eq!(scorecard["provisional"], 8, "{scorecard}");
            let recent = reviewers(&facts, "24h");
            assert_eq!(
                (
                    &row(&recent, "lyra")["units"],
                    &row(&recent, "lyra")["provisional"]
                ),
                (&json!(4), &json!(4))
            );
            assert_eq!(recent["provisional"], 8);
            let quiet = reviewers(&facts, "1h");
            assert_eq!(
                (
                    quiet["rows"].as_array().map(Vec::len),
                    &quiet["provisional"]
                ),
                (Some(0), &json!(0)),
                "a window with no review has none provisional"
            );

            // Rejecting more without being right never raises a score: a
            // reject the next run proves wrong lowers vega, and so does one
            // not judged yet.
            let raw = |payload: &Value, crew: &str| as_f64(&row(payload, crew)["raw"]);
            let before = raw(&scorecard, "vega");
            let another = task(&fixture, "another false reject");
            settle(
                &fixture,
                ReviewSettlement {
                    task_id: &another,
                    attempt: "rv-a1",
                    at: now - hours(1),
                    verdict: "reject",
                    reviewer: "vega",
                    findings: &[
                        "- `F1` [high, open] the parser drops a field\n  - Cited: src/a.rs",
                    ],
                    reviewed: &rejected,
                },
            );
            settle(
                &fixture,
                ReviewSettlement {
                    task_id: &another,
                    attempt: "rv-a2",
                    at: now - Duration::minutes(30),
                    verdict: "accept",
                    reviewer: "lyra",
                    findings: &[],
                    reviewed: &unrelated,
                },
            );
            let after_false = reviewers(
                &orbit_core::app::agent::agent_scan(&fixture.runtime).unwrap(),
                "90d",
            );
            assert_eq!(row(&after_false, "vega")["counts"]["false_rejects"], 2);
            assert!(raw(&after_false, "vega") < before, "{after_false}");
            let pending = task(&fixture, "reject not judged yet");
            settle(
                &fixture,
                ReviewSettlement {
                    task_id: &pending,
                    attempt: "rv-p1",
                    at: now - Duration::minutes(20),
                    verdict: "reject",
                    reviewer: "vega",
                    findings: &["- `F1` [critical, open] a race\n  - Cited: src/b.rs"],
                    reviewed: &rejected,
                },
            );
            let after_pending = reviewers(
                &orbit_core::app::agent::agent_scan(&fixture.runtime).unwrap(),
                "90d",
            );
            assert_eq!(
                row(&after_pending, "vega")["counts"]["findings_held"],
                8,
                "a reject earns nothing until its next run"
            );
            assert!(
                raw(&after_pending, "vega") < raw(&after_false, "vega"),
                "{after_pending}"
            );

            // A `review_missed` regression filed 20 days after lyra accepted
            // still lowers lyra's row for that review.
            let score_before = as_f64(&row(&after_pending, "lyra")["score"]);
            regression(
                &fixture,
                &old_accept,
                RegressionNature::DefectInNew,
                RegressionEscape::ReviewMissed,
            );
            let facts = orbit_core::app::agent::agent_scan(&fixture.runtime).unwrap();
            let missed = facts
                .charges()
                .iter()
                .find(|charge| {
                    charge.task_id == old_accept && charge.problem == Problem::Regression
                })
                .expect("the regression is charged");
            assert_eq!(missed.crew.as_deref(), Some("lyra"));
            assert_eq!(
                missed.anchor,
                now - Duration::days(20),
                "it falls in the window of the review"
            );
            assert!(
                missed.at - missed.anchor >= Duration::days(19),
                "filed long after the review"
            );
            let late = reviewers(&facts, "30d");
            assert_eq!(
                row(&late, "lyra")["counts"]["missed_regressions"],
                1,
                "{late}"
            );
            assert!(as_f64(&row(&reviewers(&facts, "90d"), "lyra")["score"]) < score_before);
            assert_eq!(stat(row(&late, "lyra"), "outcome_missed"), &json!(1));

            // The routes serve the same rows, and the detail names the tasks.
            let server = fixture.counted_task_server();
            let payload = json_ok(server.get(&format!(
                "/api/agents/reviewers/scorecard?{WS}&window=30d&min_support=1"
            )));
            assert_eq!(payload["status"], "ok");
            assert_eq!(row(&payload, "lyra")["counts"]["failed_fixes"], 1);
            assert_eq!(
                payload["provisional"],
                row(&payload, "lyra")["provisional"].as_u64().unwrap()
                    + row(&payload, "vega")["provisional"].as_u64().unwrap()
                    + row(&payload, "orion")["provisional"].as_u64().unwrap()
            );
            let detail = json_ok(server.get(&format!(
                "/api/agents/reviewers/detail?{WS}&window=30d&min_support=1&crew=vega"
            )));
            let term = |key: &str| {
                detail["terms"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|term| term["key"] == key)
                    .unwrap()
                    .clone()
            };
            let tasks = |key: &str| -> Vec<String> {
                term(key)["tasks"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|task| task["task_id"].as_str().unwrap().to_string())
                    .collect()
            };
            let mut false_rejects = tasks("false_rejects");
            false_rejects.sort();
            let mut expected = vec![false_reject.clone(), another.clone()];
            expected.sort();
            assert_eq!(false_rejects, expected);
            assert_eq!(tasks("findings_held"), vec![held.clone()]);
            assert_eq!(detail["provisional"], payload["provisional"]);
        },
    );
}

/// Review job findings without a verification verdict are judged by their
/// task's outcome: a landed finding holds at the severity rated on its own
/// `regression_from` link (else low), a recorded verdict still wins over the
/// outcome, and a finding dropped without one is neutral. A row with no
/// judged unit has no rank or score, is listed last with the unjudged marker,
/// and stays out of the fleet average.
#[test]
fn reviewer_scorecard_judges_unverified_job_findings_by_task_outcome() {
    isolated(
        "agents_reviewers::reviewer_scorecard_judges_unverified_job_findings_by_task_outcome",
        || {
            let fixture = Fixture::new();
            let culprit = task(&fixture, "the work the finding regressed");

            // sol's review job: two unverified findings landed, one rated
            // high on its regression link and one unrated; a third landed
            // although verification REJECTED it; a fourth was dropped
            // without a verdict; a fifth is still open.
            let sol = review_job(&fixture, "sol");
            let rated = unverified_finding(
                &fixture,
                &sol,
                "landed, rated high",
                vec![TaskRelation {
                    relation_type: TaskRelationType::RegressionFrom,
                    target: culprit.parse().unwrap(),
                    regression: Some(RegressionClassification {
                        nature: RegressionNature::DefectInNew,
                        escape: RegressionEscape::NoTest,
                        severity: DefectSeverity::High,
                        severity_source: SeveritySource::Filer,
                        sites: Vec::new(),
                    }),
                }],
            );
            settle_task(&fixture, &rated, TaskStatus::Done);
            let unrated = unverified_finding(&fixture, &sol, "landed, unrated", vec![]);
            settle_task(&fixture, &unrated, TaskStatus::Done);
            let overruled = filed_finding(&fixture, &sol, "REJECTED", None);
            settle_task(&fixture, &overruled, TaskStatus::Done);
            let duplicate = unverified_finding(&fixture, &sol, "dropped as a duplicate", vec![]);
            settle_task(&fixture, &duplicate, TaskStatus::Rejected);
            unverified_finding(&fixture, &sol, "still open", vec![]);

            // rhea's only finding was archived without landing: judged, but
            // neutral. nova's findings are all still open: unjudged.
            let rhea = review_job(&fixture, "rhea");
            let wont_fix = unverified_finding(&fixture, &rhea, "won't fix", vec![]);
            settle_task(&fixture, &wont_fix, TaskStatus::Archived);
            let nova = review_job(&fixture, "nova");
            unverified_finding(&fixture, &nova, "open one", vec![]);
            unverified_finding(&fixture, &nova, "open two", vec![]);

            let facts = orbit_core::app::agent::agent_scan(&fixture.runtime).unwrap();
            let scorecard = reviewers(&facts, "90d");
            assert_eq!(scorecard["status"], "ok", "{scorecard}");
            let sol = row(&scorecard, "sol");
            assert_eq!(
                (
                    &sol["units"],
                    &sol["counts"]["findings_held"],
                    &sol["counts"]["rejected_findings"],
                ),
                (&json!(1), &json!(5), &json!(1)),
                "landed findings hold at high (4) and the low default (1); the REJECTED verdict \
                 wins over its landing and the dropped finding costs nothing: {sol}"
            );
            assert_eq!(stat(sol, "outcome_caught"), &json!(1), "{sol}");
            let rhea = row(&scorecard, "rhea");
            assert_eq!(
                (
                    &rhea["unjudged"],
                    &rhea["counts"]["findings_held"],
                    &rhea["counts"]["rejected_findings"],
                    &rhea["score"],
                ),
                (&json!(false), &json!(0), &json!(0), &json!(0)),
                "a finding dropped without a verdict is judged and neutral: {rhea}"
            );
            let nova = row(&scorecard, "nova");
            assert_eq!(
                (
                    &nova["unjudged"],
                    &nova["rank"],
                    &nova["score"],
                    &nova["raw"]
                ),
                (&json!(true), &Value::Null, &Value::Null, &Value::Null),
                "a row whose findings are all open is unjudged: {nova}"
            );
            assert_eq!(sol["unjudged"], false);
            let order: Vec<_> = scorecard["rows"]
                .as_array()
                .unwrap()
                .iter()
                .map(|row| (row["crew"].as_str().unwrap(), row["rank"].clone()))
                .collect();
            assert_eq!(
                order,
                vec![("sol", json!(1)), ("rhea", json!(2)), ("nova", Value::Null)],
                "the unjudged row is listed after the ranked rows"
            );
            assert_eq!(
                scorecard["fleet_average"],
                json!(200),
                "the fleet average is sol's raw 400 and rhea's 0 over two units, without nova: {scorecard}"
            );

            // The route serves the marker, and the unjudged row's detail.
            let server = fixture.counted_task_server();
            let payload = json_ok(server.get(&format!(
                "/api/agents/reviewers/scorecard?{WS}&window=90d&min_support=1"
            )));
            assert_eq!(row(&payload, "nova")["unjudged"], true, "{payload}");
            let detail = json_ok(server.get(&format!(
                "/api/agents/reviewers/detail?{WS}&window=90d&min_support=1&crew=nova"
            )));
            assert_eq!(
                (&detail["row"]["unjudged"], &detail["row"]["score"]),
                (&json!(true), &Value::Null),
                "{detail}"
            );
        },
    );
}

/// A review job's filing unit counts under the effort of the executor
/// invocation that performed the filing (`implement_one` at high), not
/// under a longer gate review in the same run (at medium). Its confirmed
/// finding's credit and its rejected finding's penalty land in that same
/// model @ high row, while the gate settlement keeps its own medium row.
#[test]
fn reviewer_scorecard_attributes_review_job_units_to_filing_executor_effort() {
    isolated(
        "agents_reviewers::reviewer_scorecard_attributes_review_job_units_to_filing_executor_effort",
        || {
            use orbit_core::app::agent::agent_attribution;
            use orbit_types::identity::ReasoningEffort::{High, Medium};

            let fixture = Fixture::new();
            let now = Utc::now();
            let hours = Duration::hours;

            // orion's review job ran under implement_one at high effort;
            // the same run's independent gate review ran longer at medium.
            let review_job = task(&fixture, "delivery code review");
            implementation_run(
                &fixture,
                "jrun-orion",
                &review_job,
                "orion",
                Some("gpt-orion"),
                now - hours(3),
                now - hours(1),
            );
            append(
                &fixture,
                &review_job,
                now - hours(3) + Duration::seconds(1),
                "started",
                None,
                Some(TaskStatus::InProgress),
            );
            recorded_invocation(
                &fixture,
                ("jrun-orion", &review_job),
                "implement_one",
                "orion",
                "gpt-orion",
                High,
                60_000,
            );
            recorded_invocation(
                &fixture,
                ("jrun-orion", &review_job),
                "review",
                "vega",
                "gpt-vega",
                Medium,
                120_000,
            );
            // The gate settlement on the review job's own candidate: its
            // reviewer is vega, judged by the gate invocation above. A
            // settlement follows the invocation that produced it, and the
            // invocations above are stamped at insert time, so the gate
            // settles after them.
            settle(
                &fixture,
                ReviewSettlement {
                    task_id: &review_job,
                    attempt: "rv-gate-1",
                    at: Utc::now(),
                    verdict: "accept",
                    reviewer: "vega",
                    findings: &[],
                    reviewed: "abc1234",
                },
            );
            filed_finding(&fixture, &review_job, "CONFIRMED", Some("high"));
            filed_finding(&fixture, &review_job, "REJECTED", None);

            let facts = orbit_core::app::agent::agent_scan(&fixture.runtime).unwrap();
            let scorecard = reviewers(&facts, "90d");
            assert_eq!(scorecard["status"], "ok", "{scorecard}");
            let by_label = |label: &str| {
                scorecard["rows"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|row| row["label"] == label)
            };
            let filing = by_label("gpt-orion @ high").unwrap_or_else(|| {
                panic!("the filing unit is in its executor's high row: {scorecard}")
            });
            assert_eq!(
                (
                    &filing["units"],
                    &filing["counts"]["findings_held"],
                    &filing["counts"]["rejected_findings"],
                    &filing["reasoning_effort"],
                ),
                (&json!(1), &json!(4), &json!(1), &json!("high")),
                "confirmed credit (high severity, 4) and rejected penalty share \
                 the filing executor's row: {filing}"
            );
            assert!(
                by_label("gpt-orion @ medium").is_none()
                    && by_label("gpt-orion @ effort unknown").is_none(),
                "the gate review's medium effort must not move the filing unit: {scorecard}"
            );
            let gate = by_label("gpt-vega @ medium").unwrap_or_else(|| {
                panic!("the gate settlement keeps its own reviewer row: {scorecard}")
            });
            assert_eq!(gate["units"], json!(1), "{gate}");

            // The attribution strip charges the rejected finding to the
            // same executor population as the scorecard row.
            let strip = agent_attribution(
                &facts,
                &AgentQuery::parse(Some("90d"), Some(1)).unwrap(),
                std::time::Duration::ZERO,
            );
            let charged = strip["charged"]["reviewers"].as_array().unwrap();
            assert_eq!(
                charged
                    .iter()
                    .map(|row| (row["label"].as_str().unwrap(), row["problems"].clone()))
                    .collect::<Vec<_>>(),
                vec![("gpt-orion @ high", json!(1))],
                "credit and penalty share the filing executor population: {strip}"
            );

            // The HTTP route serves the same filing row.
            let server = fixture.counted_task_server();
            let payload = json_ok(server.get(&format!(
                "/api/agents/reviewers/scorecard?{WS}&window=90d&min_support=1"
            )));
            assert!(
                payload["rows"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|row| row["label"] == "gpt-orion @ high"
                        && row["counts"]["findings_held"] == json!(4)),
                "{payload}"
            );
        },
    );
}

/// The `reviews` selection splits the review gate's settlements from sweep
/// review jobs: each scope counts only its own units and charges, ranks its
/// own rows, and averages the fleet over its own rows. A sweep job's findings
/// never inflate the gate reviewers' benchmark, and a gate reviewer's clean
/// accepts never dilute the sweep one.
#[test]
fn reviewer_scorecard_separates_gate_settlements_from_sweep_jobs() {
    isolated(
        "agents_reviewers::reviewer_scorecard_separates_gate_settlements_from_sweep_jobs",
        || {
            let fixture = Fixture::new();
            let repo = fixture.work.parent().unwrap().to_path_buf();
            git(&repo, &["init", "-q"]);
            let reviewed = commit(&repo, &[("src/a.rs", "reviewed")]);
            let now = Utc::now();

            // vega accepts two clean PRs at the review gate.
            for (title, attempt) in [
                ("first clean PR", "rv-clean-1"),
                ("second clean PR", "rv-clean-2"),
            ] {
                let clean = task(&fixture, title);
                settle(
                    &fixture,
                    ReviewSettlement {
                        task_id: &clean,
                        attempt,
                        at: now - Duration::minutes(2),
                        verdict: "accept",
                        reviewer: "vega",
                        findings: &[],
                        reviewed: &reviewed,
                    },
                );
            }

            // sol's sweep job filed three findings that landed; it settled no
            // gate review.
            let sol = review_job(&fixture, "sol");
            for title in ["sweep one", "sweep two", "sweep three"] {
                let finding = unverified_finding(&fixture, &sol, title, vec![]);
                settle_task(&fixture, &finding, TaskStatus::Done);
            }

            let facts = orbit_core::app::agent::agent_scan(&fixture.runtime).unwrap();
            let scoped = |reviews: &str| {
                agent_scorecard(
                    &facts,
                    AgentRole::Reviewers,
                    &AgentQuery::parse(Some("30d"), Some(1))
                        .unwrap()
                        .with_reviews(Some(reviews))
                        .unwrap(),
                    std::time::Duration::ZERO,
                )
            };
            let crews = |payload: &Value| -> Vec<String> {
                payload["rows"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|row| row["crew"].as_str().unwrap().to_string())
                    .collect()
            };

            let all = scoped("all");
            assert_eq!(all["reviews"], "all", "{all}");
            assert_eq!(all["provisional"], 2, "{all}");
            assert_eq!(row(&all, "sol")["provisional"], 0, "{all}");
            assert_eq!(row(&all, "vega")["provisional"], 2, "{all}");
            assert_eq!(row(&all, "sol")["counts"]["findings_held"], 3, "{all}");
            assert_eq!(crews(&all), vec!["sol", "vega"], "{all}");
            assert_eq!(
                (&row(&all, "sol")["rank"], &row(&all, "vega")["rank"]),
                (&json!(1), &json!(2)),
                "unscoped, the sweep job outranks the gate reviewer: {all}"
            );

            let gate = scoped("gate");
            assert_eq!(gate["reviews"], "gate", "{gate}");
            assert_eq!(gate["provisional"], 2, "{gate}");
            assert_eq!(
                crews(&gate),
                vec!["vega"],
                "the sweep-only row is excluded: {gate}"
            );
            let vega = row(&gate, "vega");
            assert_eq!(
                (
                    &vega["units"],
                    stat(vega, "gate_reviews"),
                    stat(vega, "review_jobs")
                ),
                (&json!(2), &json!(2), &json!(0)),
                "{vega}"
            );
            assert_eq!(
                gate["fleet_average"], vega["raw"],
                "the gate fleet average is over gate reviews alone: {gate}"
            );

            let sweep = scoped("sweep");
            assert_eq!(sweep["reviews"], "sweep", "{sweep}");
            assert_eq!(sweep["provisional"], 0, "{sweep}");
            assert_eq!(
                crews(&sweep),
                vec!["sol"],
                "the gate-only row is excluded: {sweep}"
            );
            let sol = row(&sweep, "sol");
            assert_eq!(sol["provisional"], 0, "{sol}");
            assert_eq!(sol["counts"]["findings_held"], 3, "{sol}");
            assert_eq!(
                (
                    &sol["units"],
                    stat(sol, "gate_reviews"),
                    stat(sol, "review_jobs")
                ),
                (&json!(1), &json!(0), &json!(1)),
                "{sol}"
            );
            assert_eq!(sweep["fleet_average"], sol["raw"], "{sweep}");
            assert_ne!(
                gate["fleet_average"], sweep["fleet_average"],
                "each scope benchmarks against its own fleet"
            );

            // The route takes the same selection and refuses an unknown one.
            let server = fixture.counted_task_server();
            let payload = json_ok(server.get(&format!(
                "/api/agents/reviewers/scorecard?{WS}&window=30d&min_support=1&reviews=gate"
            )));
            assert_eq!(
                (payload["reviews"].clone(), crews(&payload)),
                (json!("gate"), vec!["vega".to_string()]),
                "{payload}"
            );
            let refused = server.get(&format!(
                "/api/agents/reviewers/scorecard?{WS}&window=30d&reviews=pr"
            ));
            assert_eq!(refused.status().as_u16(), 400);
        },
    );
}
