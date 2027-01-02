//! Landing on a mergeable head waits for the union of repository rulesets and
//! classic branch protection. When that union is empty and the forge marks no
//! check required, every check on the head is required. A head with no checks
//! still lands. These cases drive `pr_complete` through the substitute forge.

use super::accepted_landing::accepted_landing;
use super::*;

const PROTECTION_WITHOUT_CHECKS: &str = r#"{
    "url":"https://api.github.com/repos/acme/repo/branches/agent-main/protection",
    "enforce_admins":{"enabled":false},
    "required_signatures":{"enabled":false}
}"#;

/// A last base read the forge loses, its diagnostic, and whether quota lost it.
pub(super) const LOST_BASE_READS: [(&str, &str, bool); 4] = [
    ("lose_base_reread", "base could not be read again", false),
    (
        "lose_policy_reread",
        "base policy could not be read again",
        false,
    ),
    ("throttle_base_reread", "base could not be read again", true),
    (
        "throttle_policy_reread",
        "base policy could not be read again",
        true,
    ),
];

const UBUNTU: &str = "ci (ubuntu-latest)";

const MACOS: &str = "ci (macos-latest)";

/// GitHub Actions, the app behind every run these cases report by default.
const ACTIONS: u64 = 15368;

fn run(name: &str, status: &str, conclusion: &str) -> Value {
    run_from(name, status, conclusion, ACTIONS)
}

/// A check run `app` reported, outside any workflow.
fn run_from(name: &str, status: &str, conclusion: &str, app: u64) -> Value {
    json!({
        "__typename": "CheckRun",
        "name": name,
        "status": status,
        "conclusion": conclusion,
        "isRequired": false,
        "checkSuite": {"app": {"databaseId": app}, "workflowRun": null},
    })
}

fn rollup(checks: &[Value]) -> String {
    if checks.is_empty() {
        return "EMPTY".to_string();
    }
    checks
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join(",")
}

fn rules(contexts: &[&str]) -> String {
    let checks: Vec<Value> = contexts
        .iter()
        .map(|context| json!({"context": context}))
        .collect();
    json!([{
        "type": "required_status_checks",
        "parameters": {"required_status_checks": checks}
    }])
    .to_string()
}

fn classic(contexts: &[&str]) -> String {
    let checks: Vec<Value> = contexts
        .iter()
        .map(|context| json!({"context": context, "app_id": Value::Null}))
        .collect();
    json!({
        "enforce_admins": {"enabled": false},
        "required_status_checks": {
            "strict": false,
            "contexts": contexts,
            "checks": checks,
        }
    })
    .to_string()
}

/// `rollups` is one status observation per line. The last repeats.
fn plant(fx: &Fixture, rollups: &[String], rules_body: Option<&str>, protection: Option<&str>) {
    let script = vec!["policy"; rollups.len().max(1)];
    fx.script_checks(&script);
    fx.write_forge("policy-rollups", format!("{}\n", rollups.join("\n")));
    fx.write_forge("policy-merge-state", "CLEAN");
    if let Some(body) = rules_body {
        fx.write_forge("required-rules", body);
    }
    if let Some(body) = protection {
        fx.write_forge("classic-protection", body);
    }
}

fn finish(fx: &Fixture, host: &DeliveryHost, max_wait: u64) -> Res<Value> {
    let mut input = fx.complete_ungated_input();
    input["max_wait_seconds"] = json!(max_wait);
    action(host, "pr_complete", &input)
}

fn expect_landed(fx: &Fixture, host: &DeliveryHost, completed: &Value, case: &str) {
    assert_eq!(completed["merge"]["merged"], true, "{case}: {completed}");
    assert_landed_exactly(fx, host, &fx.candidate, case);
    assert!(
        !completed.to_string().contains("requires no status checks"),
        "{case}: a configured or empty head must not claim the base requires none: {completed}"
    );
}

fn expect_refusal(
    fx: &Fixture,
    host: &DeliveryHost,
    error: &OrbitError,
    needles: &[&str],
    case: &str,
) {
    let message = error.to_string();
    for needle in needles {
        assert!(
            message.contains(needle),
            "{case}: missing {needle:?} in {message}"
        );
    }
    assert_nothing_landed(fx, host, TaskStatus::Review, case);
}

fn opened(sandbox: &Path) -> (Fixture, DeliveryHost) {
    let (fx, host) = fx_host(sandbox);
    open_for_completion(&fx, &host);
    (fx, host)
}

#[test]
fn ruleset_only_lands_when_the_check_passes_and_refuses_when_it_fails() {
    isolated(
        "configured_gate::ruleset_only_lands_when_the_check_passes_and_refuses_when_it_fails",
        |sandbox| {
            let rules_body = rules(&["lint"]);
            let (fx, host) = opened(sandbox);
            plant(
                &fx,
                &[rollup(&[run("lint", "COMPLETED", "SUCCESS")])],
                Some(&rules_body),
                Some(PROTECTION_WITHOUT_CHECKS),
            );
            let completed = finish(&fx, &host, 30).unwrap_or_else(|error| panic!("pass: {error}"));
            expect_landed(&fx, &host, &completed, "ruleset pass");

            let (fx, host) = opened(sandbox);
            plant(
                &fx,
                &[rollup(&[run("lint", "COMPLETED", "FAILURE")])],
                Some(&rules_body),
                Some(PROTECTION_WITHOUT_CHECKS),
            );
            let error = finish(&fx, &host, 30).expect_err("ruleset failure");
            expect_refusal(
                &fx,
                &host,
                &error,
                &["required check 'lint' failed"],
                "ruleset failure",
            );
            assert!(
                !error.to_string().contains("requires no status checks"),
                "{error}"
            );
        },
    );
}

#[test]
fn classic_protection_is_required_even_when_admins_are_not_enforced() {
    isolated(
        "configured_gate::classic_protection_is_required_even_when_admins_are_not_enforced",
        |sandbox| {
            let protection = classic(&[UBUNTU, MACOS]);
            let passed = rollup(&[
                run(UBUNTU, "COMPLETED", "SUCCESS"),
                run(MACOS, "COMPLETED", "SUCCESS"),
            ]);
            let (fx, host) = opened(sandbox);
            plant(&fx, std::slice::from_ref(&passed), None, Some(&protection));
            let completed = finish(&fx, &host, 30).unwrap_or_else(|error| panic!("pass: {error}"));
            expect_landed(&fx, &host, &completed, "classic pass");

            let (fx, host) = opened(sandbox);
            plant(
                &fx,
                &[rollup(&[
                    run(UBUNTU, "COMPLETED", "FAILURE"),
                    run(MACOS, "COMPLETED", "SUCCESS"),
                ])],
                None,
                Some(&protection),
            );
            let error = finish(&fx, &host, 30).expect_err("classic failure");
            expect_refusal(
                &fx,
                &host,
                &error,
                &[&format!("required check '{UBUNTU}' failed")],
                "classic failure",
            );

            let (fx, host) = opened(sandbox);
            plant(
                &fx,
                &[rollup(&[
                    run(UBUNTU, "COMPLETED", "CANCELLED"),
                    run(MACOS, "COMPLETED", "SUCCESS"),
                ])],
                None,
                Some(&protection),
            );
            let error = finish(&fx, &host, 30).expect_err("classic cancelled");
            expect_refusal(
                &fx,
                &host,
                &error,
                &[&format!("required check '{UBUNTU}' was cancelled")],
                "classic cancelled",
            );

            let (fx, host) = opened(sandbox);
            plant(
                &fx,
                &[
                    rollup(&[
                        run(UBUNTU, "IN_PROGRESS", ""),
                        run(MACOS, "COMPLETED", "SUCCESS"),
                    ]),
                    passed,
                ],
                None,
                Some(&protection),
            );
            let completed = finish(&fx, &host, 30).unwrap_or_else(|error| panic!("wait: {error}"));
            assert!(
                completed["merge"]["waited_seconds"].as_u64().unwrap_or(0) > 0,
                "classic pending must be waited out: {completed}"
            );
            expect_landed(&fx, &host, &completed, "classic waited");
        },
    );
}

#[test]
fn ruleset_and_classic_checks_are_both_required() {
    isolated(
        "configured_gate::ruleset_and_classic_checks_are_both_required",
        |sandbox| {
            let rules_body = rules(&["lint"]);
            let protection = classic(&[UBUNTU]);
            let (fx, host) = opened(sandbox);
            plant(
                &fx,
                &[rollup(&[
                    run("lint", "COMPLETED", "SUCCESS"),
                    run(UBUNTU, "COMPLETED", "SUCCESS"),
                ])],
                Some(&rules_body),
                Some(&protection),
            );
            let completed = finish(&fx, &host, 30).unwrap_or_else(|error| panic!("both: {error}"));
            expect_landed(&fx, &host, &completed, "both pass");

            let (fx, host) = opened(sandbox);
            plant(
                &fx,
                &[rollup(&[
                    run("lint", "COMPLETED", "FAILURE"),
                    run(UBUNTU, "COMPLETED", "SUCCESS"),
                ])],
                Some(&rules_body),
                Some(&protection),
            );
            let error = finish(&fx, &host, 30).expect_err("ruleset half");
            expect_refusal(
                &fx,
                &host,
                &error,
                &["required check 'lint' failed"],
                "ruleset half",
            );

            let (fx, host) = opened(sandbox);
            plant(
                &fx,
                &[rollup(&[
                    run("lint", "COMPLETED", "SUCCESS"),
                    run(UBUNTU, "IN_PROGRESS", ""),
                ])],
                Some(&rules_body),
                Some(&protection),
            );
            let error = finish(&fx, &host, 1).expect_err("classic still pending");
            expect_refusal(
                &fx,
                &host,
                &error,
                &[
                    "timed out",
                    &format!("required checks still pending: {UBUNTU}"),
                ],
                "classic still pending",
            );
            assert!(
                !error.to_string().contains("requires no status checks"),
                "{error}"
            );
        },
    );
}

#[test]
fn an_unrequired_base_waits_for_every_reported_check_and_lands_a_head_with_none() {
    isolated(
        "configured_gate::an_unrequired_base_waits_for_every_reported_check_and_lands_a_head_with_none",
        |sandbox| {
            let sentence = "the base branch 'agent-main' requires no status checks";
            let (fx, host) = opened(sandbox);
            plant(&fx, &["EMPTY".to_string()], None, None);
            let completed = finish(&fx, &host, 30).unwrap_or_else(|error| panic!("empty: {error}"));
            expect_landed(&fx, &host, &completed, "no checks");

            // GitHub reports a head with no checks at all as a null rollup,
            // which still carries the base tip a merge must confirm.
            let (fx, host) = opened(sandbox);
            plant(&fx, &["NULL".to_string()], None, None);
            let completed = finish(&fx, &host, 30).unwrap_or_else(|error| panic!("null: {error}"));
            expect_landed(&fx, &host, &completed, "a null rollup");

            let (fx, host) = opened(sandbox);
            plant(
                &fx,
                &[
                    rollup(&[run("evidence", "IN_PROGRESS", "")]),
                    rollup(&[run("evidence", "COMPLETED", "SUCCESS")]),
                ],
                None,
                Some(PROTECTION_WITHOUT_CHECKS),
            );
            let completed = finish(&fx, &host, 30).unwrap_or_else(|error| panic!("wait: {error}"));
            assert!(
                completed["merge"]["waited_seconds"].as_u64().unwrap_or(0) > 0,
                "an unrequired base still waits for the head: {completed}"
            );
            expect_landed(&fx, &host, &completed, "unrequired waited");

            let (fx, host) = opened(sandbox);
            plant(
                &fx,
                &[rollup(&[
                    run("evidence", "COMPLETED", "FAILURE"),
                    run("ci/msrv", "COMPLETED", "CANCELLED"),
                ])],
                None,
                None,
            );
            let error = finish(&fx, &host, 30).expect_err("failed and cancelled");
            expect_refusal(
                &fx,
                &host,
                &error,
                &["'ci/msrv' was cancelled", "'evidence' failed", sentence],
                "failed and cancelled",
            );

            let (fx, host) = opened(sandbox);
            plant(
                &fx,
                &[rollup(&[
                    run("evidence", "COMPLETED", "FAILURE"),
                    run("ci/msrv", "IN_PROGRESS", ""),
                ])],
                None,
                None,
            );
            let error = finish(&fx, &host, 30).expect_err("failed beside pending");
            expect_refusal(
                &fx,
                &host,
                &error,
                &["'evidence' failed", sentence],
                "failed beside pending",
            );
            assert!(
                !error.to_string().contains("ci/msrv"),
                "a failure refuses without waiting out the pending check: {error}"
            );

            let (fx, host) = opened(sandbox);
            plant(
                &fx,
                &[rollup(&[
                    run("evidence", "COMPLETED", "SKIPPED"),
                    run("ci/msrv", "COMPLETED", "NEUTRAL"),
                ])],
                None,
                None,
            );
            let completed =
                finish(&fx, &host, 30).unwrap_or_else(|error| panic!("skipped: {error}"));
            expect_landed(&fx, &host, &completed, "skipped and neutral");

            let (fx, host) = opened(sandbox);
            plant(
                &fx,
                &[rollup(&[
                    run("ci/msrv", "IN_PROGRESS", ""),
                    run("evidence", "IN_PROGRESS", ""),
                ])],
                None,
                None,
            );
            let error = finish(&fx, &host, 1).expect_err("pending at the deadline");
            expect_refusal(
                &fx,
                &host,
                &error,
                &[
                    "timed out",
                    "checks still pending: ci/msrv, evidence",
                    sentence,
                ],
                "pending at the deadline",
            );
        },
    );
}

#[test]
fn an_unreadable_protection_or_rules_read_refuses_landing() {
    isolated(
        "configured_gate::an_unreadable_protection_or_rules_read_refuses_landing",
        |sandbox| {
            let (fx, host) = opened(sandbox);
            plant(
                &fx,
                &[rollup(&[run("evidence", "COMPLETED", "SUCCESS")])],
                None,
                None,
            );
            fx.write_forge("classic-protection-error", "HTTP 500: unavailable\n");
            let error = finish(&fx, &host, 30).expect_err("protection");
            expect_refusal(
                &fx,
                &host,
                &error,
                &[
                    "required-check policy for 'agent-main' could not be read",
                    "refusing to land",
                    // A server error is a lost read: completion may resume it.
                    "completion_observation_unavailable",
                ],
                "protection 500",
            );

            let (fx, host) = opened(sandbox);
            plant(
                &fx,
                &[rollup(&[run("evidence", "COMPLETED", "SUCCESS")])],
                None,
                None,
            );
            fx.write_forge("required-rules-error", "HTTP 500: rules unavailable\n");
            let error = finish(&fx, &host, 30).expect_err("rules");
            expect_refusal(
                &fx,
                &host,
                &error,
                &[
                    "required-check policy for 'agent-main' could not be read",
                    "refusing to land",
                    // A server error is a lost read: completion may resume it.
                    "completion_observation_unavailable",
                ],
                "rules 500",
            );
        },
    );
}

#[test]
fn checks_the_forge_already_requires_keep_todays_landing() {
    isolated(
        "configured_gate::checks_the_forge_already_requires_keep_todays_landing",
        |sandbox| {
            let (fx, host) = opened(sandbox);
            fx.script_checks(&["mixed_success"]);
            let completed =
                finish(&fx, &host, 30).unwrap_or_else(|error| panic!("optional: {error}"));
            expect_landed(&fx, &host, &completed, "optional coverage failure");

            let (fx, host) = opened(sandbox);
            fx.script_checks(&["unstable_failure"]);
            let error = finish(&fx, &host, 30).expect_err("unstable");
            expect_refusal(
                &fx,
                &host,
                &error,
                &["required check 'test' failed"],
                "unstable failure",
            );
            assert!(
                !error.to_string().contains("requires no status checks"),
                "{error}"
            );
        },
    );
}

#[test]
fn a_policy_answer_that_is_not_an_explicit_empty_policy_refuses_landing() {
    isolated(
        "configured_gate::a_policy_answer_that_is_not_an_explicit_empty_policy_refuses_landing",
        |sandbox| {
            let passed = rollup(&[run("evidence", "COMPLETED", "SUCCESS")]);
            let unread = "required-check policy for 'agent-main' could not be read";

            let (fx, host) = opened(sandbox);
            plant(&fx, std::slice::from_ref(&passed), None, None);
            host.script("pr.branch_policy", json!({"effective_rules": []}));
            let error = finish(&fx, &host, 30).expect_err("omitted classic protection");
            expect_refusal(
                &fx,
                &host,
                &error,
                &[unread, "classic branch protection was omitted"],
                "omitted classic protection",
            );

            let (fx, host) = opened(sandbox);
            let other = PROTECTION_WITHOUT_CHECKS.replace("agent-main", "other");
            plant(&fx, std::slice::from_ref(&passed), None, Some(&other));
            let error = finish(&fx, &host, 30).expect_err("wrong protection branch");
            expect_refusal(&fx, &host, &error, &[unread], "wrong protection branch");

            let (fx, host) = opened(sandbox);
            plant(&fx, std::slice::from_ref(&passed), Some("[{}]"), None);
            let error = finish(&fx, &host, 30).expect_err("untyped rule");
            expect_refusal(
                &fx,
                &host,
                &error,
                &[unread, "an effective rule omitted its type"],
                "untyped rule",
            );

            let (fx, host) = opened(sandbox);
            plant(&fx, std::slice::from_ref(&passed), None, None);
            fx.write_forge(
                "classic-protection-error",
                "gh: Resource not accessible; see HTTP 404 notes (HTTP 403)\n",
            );
            let error = finish(&fx, &host, 30).expect_err("403 naming 404");
            expect_refusal(&fx, &host, &error, &[unread], "403 naming 404");

            let (fx, host) = opened(sandbox);
            plant(&fx, std::slice::from_ref(&passed), None, None);
            host.script(
                "pr.branch_policy",
                json!({"effective_rules": [], "classic_protection": {"absent": true}}),
            );
            let completed =
                finish(&fx, &host, 30).unwrap_or_else(|error| panic!("explicit empty: {error}"));
            assert_eq!(completed["merge"]["merged"], true, "{completed}");
        },
    );
}

/// The status read reports `rollups` and the later head-bound read of the same
/// head reports `head_bound`, one observation per line.
fn plant_head_bound(fx: &Fixture, head_bound: &[String]) {
    fx.write_forge(
        "policy-required-rollups",
        format!("{}\n", head_bound.join("\n")),
    );
}

#[test]
fn a_newer_head_bound_failure_outweighs_an_earlier_success() {
    isolated(
        "configured_gate::a_newer_head_bound_failure_outweighs_an_earlier_success",
        |sandbox| {
            let earlier = rollup(&[run("ci", "COMPLETED", "SUCCESS")]);
            let newer = rollup(&[run("ci", "COMPLETED", "FAILURE")]);

            let (fx, host) = opened(sandbox);
            plant(
                &fx,
                std::slice::from_ref(&earlier),
                None,
                Some(&classic(&["ci"])),
            );
            plant_head_bound(&fx, std::slice::from_ref(&newer));
            let error = finish(&fx, &host, 30).expect_err("classic ci failed later");
            expect_refusal(
                &fx,
                &host,
                &error,
                &["required check 'ci' failed"],
                "classic ci failed later",
            );

            let (fx, host) = opened(sandbox);
            plant(&fx, std::slice::from_ref(&earlier), None, None);
            plant_head_bound(&fx, std::slice::from_ref(&newer));
            let error = finish(&fx, &host, 30).expect_err("unrequired ci failed later");
            expect_refusal(
                &fx,
                &host,
                &error,
                &["'ci' failed", "requires no status checks"],
                "unrequired ci failed later",
            );

            let (fx, host) = opened(sandbox);
            plant(&fx, std::slice::from_ref(&earlier), None, None);
            plant_head_bound(&fx, &["EMPTY".to_string()]);
            let error = finish(&fx, &host, 1).expect_err("ci vanished");
            expect_refusal(
                &fx,
                &host,
                &error,
                &["check evidence disagreed between reads of the same head: ci"],
                "ci vanished",
            );
        },
    );
}

#[test]
fn a_review_owed_check_is_judged_on_the_newest_read() {
    isolated(
        "configured_gate::a_review_owed_check_is_judged_on_the_newest_read",
        |sandbox| {
            let finish_owed = |fx: &Fixture, host: &DeliveryHost, max_wait: u64| {
                let mut input = fx.complete_ungated_input();
                input["max_wait_seconds"] = json!(max_wait);
                input["landing_owed_hosted_checks"] = json!(["review-check"]);
                action(host, "pr_complete", &input)
            };
            let protection = classic(&["ci"]);
            let both_passed = rollup(&[
                run("ci", "COMPLETED", "SUCCESS"),
                run("review-check", "COMPLETED", "SUCCESS"),
            ]);
            let newer_failed = rollup(&[
                run("ci", "COMPLETED", "SUCCESS"),
                run("review-check", "COMPLETED", "FAILURE"),
            ]);
            let newer_run_failed = rollup(&[
                run("ci", "COMPLETED", "SUCCESS"),
                run("review-check", "COMPLETED", "SUCCESS"),
                run("review-check", "COMPLETED", "FAILURE"),
            ]);
            let newer_pending = rollup(&[
                run("ci", "COMPLETED", "SUCCESS"),
                run("review-check", "IN_PROGRESS", ""),
            ]);
            let newer_skipped = rollup(&[
                run("ci", "COMPLETED", "SUCCESS"),
                run("review-check", "COMPLETED", "SKIPPED"),
            ]);

            // Agreement: same GitHub read count as before (1 status + 2 required_checks).
            let (fx, host) = opened(sandbox);
            plant(
                &fx,
                std::slice::from_ref(&both_passed),
                None,
                Some(&protection),
            );
            plant_head_bound(&fx, std::slice::from_ref(&both_passed));
            let calls_before = fx.forge_lines("calls").len();
            let completed =
                finish_owed(&fx, &host, 30).unwrap_or_else(|error| panic!("agreed pass: {error}"));
            expect_landed(&fx, &host, &completed, "agreed pass");
            let calls = fx.forge_lines("calls");
            let after_open = &calls[calls_before..];
            let merge_pos = after_open
                .iter()
                .position(|call| call.contains("/merge"))
                .expect("one merge call");
            let status_reads_before_merge = after_open[..merge_pos]
                .iter()
                .filter(|call| call.as_str() == "pr view")
                .count();
            assert_eq!(
                status_reads_before_merge, 1,
                "agreed pass: no extra status read before merge: {after_open:?}"
            );
            let graphql_reads_before_merge = after_open[..merge_pos]
                .iter()
                .filter(|call| call.as_str() == "api graphql")
                .count();
            assert_eq!(
                graphql_reads_before_merge, 3,
                "agreed pass: same GraphQL reads before merge: {after_open:?}"
            );

            // Review-owed check passed on status read, failed on newer read.
            for (case, newer) in [
                ("newer failure", &newer_failed),
                ("new failing run alongside pass", &newer_run_failed),
            ] {
                let (fx, host) = opened(sandbox);
                plant(
                    &fx,
                    std::slice::from_ref(&both_passed),
                    None,
                    Some(&protection),
                );
                plant_head_bound(&fx, std::slice::from_ref(newer));
                let error = finish_owed(&fx, &host, 30).expect_err(case);
                expect_refusal(
                    &fx,
                    &host,
                    &error,
                    &["hosted check 'review-check' failed"],
                    case,
                );
                assert!(fx.merge_requests().is_empty(), "{case}: no merge sent");
            }

            // Disagreement (status says pass, newer read says skipped) with no wait budget.
            let (fx, host) = opened(sandbox);
            plant(
                &fx,
                std::slice::from_ref(&both_passed),
                None,
                Some(&protection),
            );
            plant_head_bound(&fx, std::slice::from_ref(&newer_skipped));
            let error = finish_owed(&fx, &host, 0).expect_err("disagreed skipped zero budget");
            expect_refusal(
                &fx,
                &host,
                &error,
                &["check evidence disagreed between reads of the same head: review-check"],
                "disagreed skipped zero budget",
            );
            assert!(
                fx.merge_requests().is_empty(),
                "disagreed skipped zero budget: no merge sent"
            );

            // Disagreement (status says pass, newer read says pending) leads to
            // one more read within the time limit, then merges once both agree.
            let (fx, host) = opened(sandbox);
            plant(
                &fx,
                &[both_passed.clone(), both_passed.clone()],
                None,
                Some(&protection),
            );
            plant_head_bound(&fx, &[newer_pending, both_passed]);
            let calls_before = fx.forge_lines("calls").len();
            let completed = finish_owed(&fx, &host, 30)
                .unwrap_or_else(|error| panic!("disagreed then agreed: {error}"));
            assert!(
                completed["merge"]["waited_seconds"].as_u64().unwrap_or(0) > 0,
                "disagreement must wait and re-read before merging: {completed}"
            );
            let calls = fx.forge_lines("calls");
            let after_open = &calls[calls_before..];
            let merge_pos = after_open
                .iter()
                .position(|call| call.contains("/merge"))
                .expect("one merge call");
            let status_reads_before_merge = after_open[..merge_pos]
                .iter()
                .filter(|call| call.as_str() == "pr view")
                .count();
            assert_eq!(
                status_reads_before_merge, 2,
                "disagreement must trigger one more read before merge: {after_open:?}"
            );
            expect_landed(&fx, &host, &completed, "disagreed then agreed");
        },
    );
}

/// Classic protection pinning each context to an app.
fn classic_pinned(checks: &[(&str, u64)]) -> String {
    let listed: Vec<Value> = checks
        .iter()
        .map(|(context, app)| json!({"context": context, "app_id": app}))
        .collect();
    let contexts: Vec<&str> = checks.iter().map(|(context, _)| *context).collect();
    json!({
        "enforce_admins": {"enabled": false},
        "required_status_checks": {"strict": false, "contexts": contexts, "checks": listed}
    })
    .to_string()
}

/// A ruleset pinning each context to an integration.
fn rules_pinned(checks: &[(&str, u64)]) -> String {
    let listed: Vec<Value> = checks
        .iter()
        .map(|(context, app)| json!({"context": context, "integration_id": app}))
        .collect();
    json!([{
        "type": "required_status_checks",
        "parameters": {"required_status_checks": listed}
    }])
    .to_string()
}

#[test]
fn a_check_from_another_app_does_not_satisfy_a_pinned_source() {
    isolated(
        "configured_gate::a_check_from_another_app_does_not_satisfy_a_pinned_source",
        |sandbox| {
            let other_app = rollup(&[run_from("ci", "COMPLETED", "SUCCESS", 2)]);
            let pending = "required checks still pending: ci from app 1";
            for (case, rules_body, protection) in [
                ("classic app_id", None, Some(classic_pinned(&[("ci", 1)]))),
                (
                    "ruleset integration_id",
                    Some(rules_pinned(&[("ci", 1)])),
                    None,
                ),
            ] {
                let (fx, host) = opened(sandbox);
                plant(
                    &fx,
                    std::slice::from_ref(&other_app),
                    rules_body.as_deref(),
                    protection.as_deref(),
                );
                let error = finish(&fx, &host, 1).expect_err(case);
                expect_refusal(&fx, &host, &error, &["timed out", pending], case);
            }

            let protection = classic_pinned(&[("ci", 1)]);
            // GitHub answers `isRequired` on a StatusContext too; one without
            // it is an unreadable answer, not a bare status.
            let status = json!({
                "__typename": "StatusContext",
                "context": "ci",
                "state": "SUCCESS",
                "isRequired": false,
            });
            let (fx, host) = opened(sandbox);
            plant(&fx, &[rollup(&[status])], None, Some(&protection));
            let error = finish(&fx, &host, 1).expect_err("bare status");
            expect_refusal(&fx, &host, &error, &["timed out", pending], "bare status");

            let mut unknown = run("ci", "COMPLETED", "SUCCESS");
            unknown["checkSuite"]["app"] = Value::Null;
            let (fx, host) = opened(sandbox);
            plant(&fx, &[rollup(&[unknown])], None, Some(&protection));
            let error = finish(&fx, &host, 1).expect_err("unknown app");
            expect_refusal(&fx, &host, &error, &["timed out", pending], "unknown app");

            let mut aliased = run_from("build", "COMPLETED", "SUCCESS", 1);
            aliased["checkSuite"]["workflowRun"] =
                json!({"workflow": {"databaseId": 9, "name": "CI"}});
            let (fx, host) = opened(sandbox);
            plant(
                &fx,
                &[rollup(&[aliased])],
                None,
                Some(&classic_pinned(&[("CI / build", 1)])),
            );
            let error = finish(&fx, &host, 1).expect_err("workflow alias");
            expect_refusal(
                &fx,
                &host,
                &error,
                &[
                    "timed out",
                    "required checks still pending: CI / build from app 1",
                ],
                "workflow alias",
            );

            let (fx, host) = opened(sandbox);
            plant(
                &fx,
                &[rollup(&[
                    run_from("ci", "COMPLETED", "SUCCESS", 2),
                    run_from("ci", "COMPLETED", "SUCCESS", 1),
                ])],
                None,
                Some(&protection),
            );
            let completed =
                finish(&fx, &host, 30).unwrap_or_else(|error| panic!("pinned pass: {error}"));
            expect_landed(&fx, &host, &completed, "pinned pass");
        },
    );
}

#[test]
fn a_skip_passes_a_required_check_only_when_it_never_failed() {
    isolated(
        "configured_gate::a_skip_passes_a_required_check_only_when_it_never_failed",
        |sandbox| {
            let protection = classic(&["ci"]);
            let skipped = rollup(&[run("ci", "COMPLETED", "SKIPPED")]);
            let unproven = "required check 'ci' has no successful run on the current head";

            let (fx, host) = opened(sandbox);
            plant(&fx, std::slice::from_ref(&skipped), None, Some(&protection));
            fx.write_forge(
                "policy-history",
                r#"{"pageInfo":{"hasNextPage":true},"nodes":[]}"#,
            );
            let error = finish(&fx, &host, 30).expect_err("incomplete history");
            expect_refusal(&fx, &host, &error, &[unproven], "incomplete history");

            let failed_before = json!({"pageInfo": {"hasNextPage": false}, "nodes": [{
                "app": {"databaseId": ACTIONS},
                "workflowRun": null,
                "checkRuns": {"pageInfo": {"hasNextPage": false}, "nodes": [{"name": "ci"}]},
            }]});
            let (fx, host) = opened(sandbox);
            plant(&fx, std::slice::from_ref(&skipped), None, Some(&protection));
            fx.write_forge("policy-history", failed_before.to_string());
            let error = finish(&fx, &host, 30).expect_err("failed then skipped");
            expect_refusal(&fx, &host, &error, &[unproven], "failed then skipped");

            let (fx, host) = opened(sandbox);
            plant(&fx, std::slice::from_ref(&skipped), None, None);
            fx.write_forge("policy-history", failed_before.to_string());
            let error = finish(&fx, &host, 30).expect_err("unrequired failed then skipped");
            expect_refusal(
                &fx,
                &host,
                &error,
                &[
                    "'ci' has no successful run on the current head",
                    "requires no status checks",
                ],
                "unrequired failed then skipped",
            );

            let (fx, host) = opened(sandbox);
            plant(&fx, std::slice::from_ref(&skipped), None, Some(&protection));
            let completed =
                finish(&fx, &host, 30).unwrap_or_else(|error| panic!("never failed: {error}"));
            expect_landed(&fx, &host, &completed, "never-failed skip");
        },
    );
}

#[test]
fn a_base_that_moves_after_the_verdict_refuses_the_merge() {
    isolated(
        "configured_gate::a_base_that_moves_after_the_verdict_refuses_the_merge",
        |sandbox| {
            let protection = classic(&["ci"]);
            let passed = rollup(&[run("ci", "COMPLETED", "SUCCESS")]);
            for (case, needle) in [
                ("retarget", "now targets base 'other-base'"),
                ("policy", "changed its required-check policy"),
                ("advance+policy", "changed its required-check policy"),
                ("omit_base_tip", "did not report the tip of base"),
                ("fail_base_reread", "base could not be read again"),
                ("deny_policy_reread", "base policy could not be read again"),
                (
                    "missing_rules_reread",
                    "base policy could not be read again",
                ),
            ] {
                let (fx, host) = opened(sandbox);
                plant(&fx, std::slice::from_ref(&passed), None, Some(&protection));
                fx.write_forge("move-base", case);
                let error = finish(&fx, &host, 30).expect_err(case);
                assert!(
                    matches!(
                        error,
                        OrbitError::DeliveryRefused {
                            refusal: orbit_types::workflow::DeliveryRefusal::EvidenceStale,
                            ..
                        }
                    ),
                    "{case}: expected EvidenceStale hold, got {error:?}"
                );
                let needles = ["delivery_evidence_stale", needle, "no merge was sent"];
                if case == "advance+policy" {
                    // The substitute itself advanced the base, so only the
                    // merge request and the refusal show nothing landed.
                    let message = error.to_string();
                    for needle in needles {
                        assert!(message.contains(needle), "{case}: {needle:?} in {message}");
                    }
                    assert_eq!(host.status(TASK_ID), TaskStatus::Review, "{case}");
                } else {
                    expect_refusal(&fx, &host, &error, &needles, case);
                }
                assert!(
                    !fx.forge.join("merge-requests").exists(),
                    "{case}: no merge request was sent"
                );
                assert_eq!(
                    fx.status_reads(),
                    1,
                    "{case}: must refuse immediately without repolling"
                );
            }

            // An unreported base tip on the initial verdict also refuses immediately.
            let (fx, host) = opened(sandbox);
            plant(&fx, std::slice::from_ref(&passed), None, Some(&protection));
            fx.write_forge("omit-base-tip", "1");
            let error = finish(&fx, &host, 30).expect_err("unreported verdict tip");
            assert!(
                matches!(
                    error,
                    OrbitError::DeliveryRefused {
                        refusal: orbit_types::workflow::DeliveryRefusal::EvidenceStale,
                        ..
                    }
                ),
                "unreported verdict tip: {error:?}"
            );
            expect_refusal(
                &fx,
                &host,
                &error,
                &[
                    "delivery_evidence_stale",
                    "did not report the tip of base 'agent-main'",
                    "no merge was sent",
                ],
                "unreported verdict tip",
            );
            assert!(
                !fx.forge.join("merge-requests").exists(),
                "unreported verdict tip: no merge request was sent"
            );
            assert_eq!(fx.status_reads(), 1, "unreported verdict tip: no repoll");

            let (fx, host) = opened(sandbox);
            plant(&fx, std::slice::from_ref(&passed), None, Some(&protection));
            let completed =
                finish(&fx, &host, 30).unwrap_or_else(|error| panic!("unchanged base: {error}"));
            expect_landed(&fx, &host, &completed, "unchanged base");
        },
    );
}

/// A last base read lost to transport or quota saw no change, so completion
/// reports an unavailable observation and sends no merge.
#[test]
fn a_last_base_read_lost_before_the_merge_is_unavailable_not_stale() {
    isolated(
        "configured_gate::a_last_base_read_lost_before_the_merge_is_unavailable_not_stale",
        |sandbox| {
            let passed = rollup(&[run("ci", "COMPLETED", "SUCCESS")]);
            for (case, needle, quota) in LOST_BASE_READS {
                let (fx, host) = opened(sandbox);
                plant(
                    &fx,
                    std::slice::from_ref(&passed),
                    None,
                    Some(&classic(&["ci"])),
                );
                fx.write_forge("move-base", case);
                let error = finish(&fx, &host, 30).expect_err(case);
                if quota {
                    assert!(
                        matches!(
                            error,
                            OrbitError::DeliveryRefused {
                                refusal: DeliveryRefusal::ForgeObservationUnavailable,
                                ..
                            }
                        ),
                        "{case}: {error:?}"
                    );
                } else {
                    assert_eq!(
                        error.private_vcs_failure().map(|failure| failure.class),
                        Some(PrivateVcsFailureClass::CompletionObservationUnavailable),
                        "{case}: {error:?}"
                    );
                }
                expect_refusal(
                    &fx,
                    &host,
                    &error,
                    &["completion_observation_unavailable", needle],
                    case,
                );
                assert!(
                    !error.to_string().contains("delivery_evidence_stale"),
                    "{case}: {error}"
                );
                assert!(fx.merge_requests().is_empty(), "{case}: no merge was sent");
            }
        },
    );
}

/// Expire the completion deadline during the `occurrence`-th `label` read:
/// the probe moves the prerequisite clock past the 30-second budget once
/// that read completes, so the read answers as a budget expiry.
fn expire_on_nth_read(
    host: &DeliveryHost,
    input: &Value,
    label: &str,
    occurrence: u32,
    case: &str,
) -> OrbitError {
    const START: u64 = 1_000_000;
    let clock = std::rc::Rc::new(std::cell::Cell::new(START));
    let sampled = std::rc::Rc::clone(&clock);
    let reads = std::rc::Rc::new(std::cell::Cell::new(0_u32));
    let counted = std::rc::Rc::clone(&reads);
    let observed = std::rc::Rc::new(std::cell::Cell::new(false));
    let seen = std::rc::Rc::clone(&observed);
    let expected_label = label.to_owned();
    let result = orbit_engine::test_support::with_prerequisite_clock(
        move || sampled.get(),
        move |actual, _| {
            if actual == expected_label {
                counted.set(counted.get() + 1);
                if counted.get() == occurrence {
                    seen.set(true);
                    clock.set(START + 60_000);
                }
            }
        },
        || action(host, "pr_complete", input),
    );
    assert!(
        observed.get(),
        "{case}: {label} read #{occurrence} carries the deadline"
    );
    result.expect_err(case)
}

/// The final base rereads before the merge carry the completion deadline:
/// expiry during either one holds as `delivery_completion_budget_expired`
/// and sends no merge, never as stale evidence. The landing verdict reads
/// are the first GraphQL and branch-rules reads; the rereads before the
/// merge are the second each.
#[test]
fn a_last_base_read_deadline_expiry_is_budget_expired_not_stale() {
    isolated(
        "configured_gate::a_last_base_read_deadline_expiry_is_budget_expired_not_stale",
        |sandbox| {
            let passed = rollup(&[run("ci", "COMPLETED", "SUCCESS")]);
            for (case, label, needle) in [
                (
                    "base reread",
                    "PR required checks",
                    "base could not be read again",
                ),
                (
                    "policy reread",
                    "PR branch rules",
                    "base policy could not be read again",
                ),
            ] {
                let (fx, host) = opened(sandbox);
                plant(
                    &fx,
                    std::slice::from_ref(&passed),
                    None,
                    Some(&classic(&["ci"])),
                );
                let mut input = fx.complete_ungated_input();
                input["max_wait_seconds"] = json!(30);
                let error = expire_on_nth_read(&host, &input, label, 2, case);
                assert!(
                    matches!(
                        error,
                        OrbitError::DeliveryRefused {
                            refusal: DeliveryRefusal::CompletionBudgetExpired,
                            ..
                        }
                    ),
                    "{case}: expected CompletionBudgetExpired hold, got {error:?}"
                );
                expect_refusal(
                    &fx,
                    &host,
                    &error,
                    &[
                        "delivery_completion_budget_expired",
                        needle,
                        "no merge was sent",
                    ],
                    case,
                );
                assert!(
                    !error.to_string().contains("delivery_evidence_stale"),
                    "{case}: {error}"
                );
                assert!(fx.merge_requests().is_empty(), "{case}: no merge was sent");
            }
        },
    );
}

#[test]
fn a_base_tip_advance_before_merge_rereads_and_lands_within_limits() {
    isolated(
        "configured_gate::a_base_tip_advance_before_merge_rereads_and_lands_within_limits",
        |sandbox| {
            let protection = classic(&["ci"]);
            let passed = rollup(&[run("ci", "COMPLETED", "SUCCESS")]);
            let pending = rollup(&[run("ci", "IN_PROGRESS", "")]);
            let failed = rollup(&[run("ci", "COMPLETED", "FAILURE")]);

            // One tip advance (same base name, same policy): no merge on old
            // evidence; rereads PR and required checks against the new tip and
            // merges once that verdict passes.
            let (fx, host) = opened(sandbox);
            let initial_base = fx.remote_tip(BASE);
            plant(&fx, std::slice::from_ref(&passed), None, Some(&protection));
            fx.write_forge("move-base", "advance");
            let completed =
                finish(&fx, &host, 30).unwrap_or_else(|error| panic!("single advance: {error}"));
            expect_landed(&fx, &host, &completed, "single advance");
            assert!(
                completed["merge"]["waited_seconds"].as_u64().unwrap_or(0) > 0,
                "single advance must wait one poll before rereading: {completed}"
            );
            assert!(
                fx.status_reads() >= 2,
                "single advance must reread status against the new tip"
            );
            let calls = fx.forge_lines("calls");
            let merge_pos = calls
                .iter()
                .position(|call| call.contains("/merge"))
                .expect("one merge call");
            let status_reads_before_merge = calls[..merge_pos]
                .iter()
                .filter(|call| call.as_str() == "pr view")
                .count();
            assert!(
                status_reads_before_merge >= 2,
                "single advance must send no merge on the old evidence: {calls:?}"
            );
            let landed = completed["merge"]["landed_commit"]
                .as_str()
                .expect("landed commit");
            let landed_parent = fx.remote_parent(landed);
            assert_ne!(
                landed_parent, initial_base,
                "merge must land on the advanced base tip, not the stale one"
            );

            // Two consecutive advances still fit under the 3-attempt ceiling.
            let (fx, host) = opened(sandbox);
            plant(&fx, std::slice::from_ref(&passed), None, Some(&protection));
            fx.write_forge("move-base", "advance");
            fx.write_forge("move-base-remaining", "2");
            let completed =
                finish(&fx, &host, 30).unwrap_or_else(|error| panic!("two advances: {error}"));
            expect_landed(&fx, &host, &completed, "two advances");
            assert!(
                fx.status_reads() >= 3,
                "two advances must reread on each new tip"
            );

            // Attempt ceiling exhausted (3 advances): holds with
            // delivery_evidence_stale, sends no merge, names ceiling and recovery.
            let (fx, host) = opened(sandbox);
            plant(&fx, std::slice::from_ref(&passed), None, Some(&protection));
            fx.write_forge("move-base", "advance");
            fx.write_forge("move-base-remaining", "4");
            let error = finish(&fx, &host, 30).expect_err("attempt ceiling");
            assert!(
                matches!(
                    error,
                    OrbitError::DeliveryRefused {
                        refusal: orbit_types::workflow::DeliveryRefusal::EvidenceStale,
                        ..
                    }
                ),
                "attempt ceiling: expected EvidenceStale hold, got {error:?}"
            );
            let message = error.to_string();
            for needle in [
                "delivery_evidence_stale",
                "moved from",
                "attempt 3 of 3",
                "no merge was sent",
                "stays in review",
                "Next step:",
                "--auto-fix",
            ] {
                assert!(
                    message.contains(needle),
                    "attempt ceiling: missing {needle:?} in {message}"
                );
            }
            assert!(
                !fx.forge.join("merge-requests").exists(),
                "attempt ceiling: no merge request was sent"
            );
            assert_eq!(fx.status_reads(), 3, "attempt ceiling: three polls total");
            assert_eq!(host.status(TASK_ID), TaskStatus::Review, "attempt ceiling");

            // Completion deadline exhausted (zero budget and short budget):
            // holds with delivery_evidence_stale, sends no merge, names recovery.
            for (case, max_wait, expected_reads) in
                [("zero deadline", 0, 1), ("short deadline", 10, 2)]
            {
                let (fx, host) = opened(sandbox);
                plant(&fx, std::slice::from_ref(&passed), None, Some(&protection));
                fx.write_forge("move-base", "advance");
                fx.write_forge("move-base-remaining", "4");
                let error = finish(&fx, &host, max_wait).expect_err(case);
                assert!(
                    matches!(
                        error,
                        OrbitError::DeliveryRefused {
                            refusal: orbit_types::workflow::DeliveryRefusal::EvidenceStale,
                            ..
                        }
                    ),
                    "{case}: expected EvidenceStale hold, got {error:?}"
                );
                let message = error.to_string();
                for needle in [
                    "delivery_evidence_stale",
                    "moved from",
                    "completion deadline reached",
                    "no merge was sent",
                    "stays in review",
                    "Next step:",
                    "--auto-fix",
                ] {
                    assert!(
                        message.contains(needle),
                        "{case}: missing {needle:?} in {message}"
                    );
                }
                assert!(
                    !fx.forge.join("merge-requests").exists(),
                    "{case}: no merge request was sent"
                );
                assert_eq!(
                    fx.status_reads(),
                    expected_reads,
                    "{case}: poll count matches budget"
                );
                assert_eq!(host.status(TASK_ID), TaskStatus::Review, "{case}");
            }

            // New tip whose required checks fail is never merged.
            let (fx, host) = opened(sandbox);
            plant(&fx, &[passed.clone(), failed], None, Some(&protection));
            fx.write_forge("move-base", "advance");
            let error = finish(&fx, &host, 30).expect_err("new tip check failed");
            let message = error.to_string();
            assert!(
                message.contains("required check 'ci' failed"),
                "new tip check failed: {message}"
            );
            assert!(
                !fx.forge.join("merge-requests").exists(),
                "new tip check failed: no merge request was sent"
            );
            assert_eq!(
                host.status(TASK_ID),
                TaskStatus::Review,
                "new tip check failed"
            );

            // New tip whose required checks stay pending past the deadline is
            // never merged.
            let (fx, host) = opened(sandbox);
            plant(&fx, &[passed, pending], None, Some(&protection));
            fx.write_forge("move-base", "advance");
            let error = finish(&fx, &host, 10).expect_err("new tip check pending");
            let message = error.to_string();
            assert!(
                message.contains("timed out")
                    && message.contains("required checks still pending: ci"),
                "new tip check pending: {message}"
            );
            assert!(
                !fx.forge.join("merge-requests").exists(),
                "new tip check pending: no merge request was sent"
            );
            assert_eq!(
                host.status(TASK_ID),
                TaskStatus::Review,
                "new tip check pending"
            );
        },
    );
}

#[test]
fn a_head_a_local_gate_holds_never_arms_auto_merge() {
    isolated(
        "configured_gate::a_head_a_local_gate_holds_never_arms_auto_merge",
        |sandbox| {
            // No policy anywhere and `ci` still running: only the local
            // every-reported-check gate holds this head, so GitHub's
            // auto-merge would merge it at once.
            let (fx, host) = opened(sandbox);
            plant(&fx, &[rollup(&[run("ci", "IN_PROGRESS", "")])], None, None);
            let mut input = fx.complete_ungated_input();
            input.as_object_mut().unwrap().remove("published_head_sha");
            input["max_wait_seconds"] = json!(1);
            let error = action(&host, "pr_complete", &input).expect_err("pending");
            expect_refusal(&fx, &host, &error, &["timed out", "ci"], "no policy");
            let calls = fx.forge_lines("calls");
            assert!(
                !calls.iter().any(|call| call.starts_with("pr merge")),
                "no auto-merge was armed: {calls:?}"
            );
            assert!(
                !fx.forge.join("merge-requests").exists(),
                "no merge was sent"
            );
        },
    );
}

#[test]
fn unpinned_ungated_completion_does_not_arm_auto_merge_on_blocked_head() {
    isolated(
        "configured_gate::unpinned_ungated_completion_does_not_arm_auto_merge_on_blocked_head",
        |sandbox| {
            // [ORB-39484] Mixed ruleset (BLOCKED, isRequired=true pending) +
            // classic protection (enforce_admins: false, second check unreported)
            // on an unpinned, ungated pr_complete: must wait like the pinned
            // path and never arm `gh pr merge --auto`.
            let (fx, host) = opened(sandbox);
            let mut req_pending = run(UBUNTU, "IN_PROGRESS", "");
            req_pending["isRequired"] = json!(true);
            plant(
                &fx,
                &[rollup(&[req_pending])],
                Some(&rules(&[UBUNTU])),
                Some(&classic(&[MACOS])),
            );
            fx.write_forge("policy-merge-state", "BLOCKED");
            let mut input = fx.complete_ungated_input();
            input.as_object_mut().unwrap().remove("published_head_sha");
            input["max_wait_seconds"] = json!(1);
            let error = action(&host, "pr_complete", &input).expect_err("pending");
            expect_refusal(&fx, &host, &error, &["timed out"], "unpinned blocked");
            let calls = fx.forge_lines("calls");
            assert!(
                !calls.iter().any(|call| call.starts_with("pr merge")),
                "unpinned ungated pr_complete must not arm auto-merge: {calls:?}"
            );
            assert!(
                !fx.forge.join("merge-requests").exists(),
                "no merge was sent"
            );

            // On a CLEAN head with only the ruleset check passing and the
            // classic check still unreported, the same unpinned run also waits
            // without sending any merge request.
            let (fx, host) = opened(sandbox);
            let mut req_passed = run(UBUNTU, "COMPLETED", "SUCCESS");
            req_passed["isRequired"] = json!(true);
            plant(
                &fx,
                &[rollup(&[req_passed])],
                Some(&rules(&[UBUNTU])),
                Some(&classic(&[MACOS])),
            );
            let mut input = fx.complete_ungated_input();
            input.as_object_mut().unwrap().remove("published_head_sha");
            input["max_wait_seconds"] = json!(1);
            let error = action(&host, "pr_complete", &input).expect_err("classic pending");
            expect_refusal(
                &fx,
                &host,
                &error,
                &["timed out", MACOS],
                "unpinned classic",
            );
            let calls = fx.forge_lines("calls");
            assert!(
                !calls.iter().any(|call| call.starts_with("pr merge")),
                "unpinned ungated pr_complete must not merge past unreported classic check: {calls:?}"
            );
        },
    );
}

/// A required `evidence` job of the Actions app's workflow 7, in workflow run
/// `run_id`.
fn evidence(run_id: u64, conclusion: &str) -> Value {
    json!({
        "__typename": "CheckRun",
        "name": "evidence",
        "status": "COMPLETED",
        "conclusion": conclusion,
        "isRequired": true,
        "checkSuite": {
            "app": {"databaseId": ACTIONS},
            "workflowRun": {
                "databaseId": run_id,
                "workflow": {"databaseId": 7, "name": "Test evidence"},
            },
        },
    })
}

/// `check` as a run of another workflow.
fn from_workflow(mut check: Value, workflow: u64) -> Value {
    check["checkSuite"]["workflowRun"]["workflow"]["databaseId"] = json!(workflow);
    check
}

/// `check` without the workflow run that reported it.
fn without_run(mut check: Value) -> Value {
    check["checkSuite"]["workflowRun"]["databaseId"] = Value::Null;
    check
}

/// `check` as one GitHub does not flag required for the pull request.
fn named_by_policy(mut check: Value) -> Value {
    check["isRequired"] = json!(false);
    check
}

/// A job of the same name in optional workflow 8.
fn optional_twin(run_id: u64, conclusion: &str) -> Value {
    named_by_policy(from_workflow(evidence(run_id, conclusion), 8))
}

/// A failed required check refuses on both routes whatever another run says.
/// The refusal explains a separate pass, and otherwise reads as before.
#[test]
fn a_failed_required_check_refuses_and_names_a_separate_pass() {
    isolated(
        "configured_gate::a_failed_required_check_refuses_and_names_a_separate_pass",
        |sandbox| {
            // The failed run and the separate pass the refusal names.
            let named = Some((501, 502));
            let failed = || evidence(501, "FAILURE");
            for (case, runs, explains) in [
                (
                    "a separate run passed",
                    vec![failed(), evidence(502, "SUCCESS")],
                    named,
                ),
                (
                    "only branch policy names the check",
                    vec![
                        named_by_policy(failed()),
                        named_by_policy(evidence(502, "SUCCESS")),
                    ],
                    named,
                ),
                (
                    "the pass is reported first",
                    vec![evidence(502, "SUCCESS"), failed()],
                    named,
                ),
                (
                    "it failed twice and passed on a rerun of the first run",
                    vec![failed(), evidence(503, "FAILURE"), evidence(501, "SUCCESS")],
                    Some((503, 501)),
                ),
                (
                    "the failure with a separate pass is reported first",
                    vec![evidence(503, "FAILURE"), failed(), evidence(501, "SUCCESS")],
                    Some((503, 501)),
                ),
                (
                    "another failure of it names no run",
                    vec![without_run(failed()), failed(), evidence(502, "SUCCESS")],
                    named,
                ),
                (
                    "its failed run is unknown",
                    vec![without_run(failed()), evidence(502, "SUCCESS")],
                    None,
                ),
                ("no other run", vec![failed()], None),
                (
                    "a job of the same run passed",
                    vec![failed(), evidence(501, "SUCCESS")],
                    None,
                ),
                (
                    "the separate run was skipped",
                    vec![failed(), evidence(502, "SKIPPED")],
                    None,
                ),
                (
                    "an optional workflow failed and passed the same job",
                    vec![
                        failed(),
                        optional_twin(503, "FAILURE"),
                        optional_twin(502, "SUCCESS"),
                    ],
                    None,
                ),
                (
                    "the optional workflow's runs are reported first",
                    vec![
                        optional_twin(502, "SUCCESS"),
                        optional_twin(503, "FAILURE"),
                        failed(),
                    ],
                    None,
                ),
                (
                    "policy names two workflows' checks and only one also passed",
                    vec![
                        optional_twin(503, "FAILURE"),
                        named_by_policy(failed()),
                        named_by_policy(evidence(502, "SUCCESS")),
                    ],
                    named,
                ),
                (
                    "a separate pass beside an optional workflow's runs",
                    vec![
                        optional_twin(503, "FAILURE"),
                        optional_twin(504, "SUCCESS"),
                        failed(),
                        evidence(502, "SUCCESS"),
                    ],
                    named,
                ),
                (
                    "another workflow passed",
                    vec![failed(), from_workflow(evidence(502, "SUCCESS"), 8)],
                    None,
                ),
            ] {
                for route in ["pr_complete", "handoff_land"] {
                    let case = format!("{case} through {route}");
                    in_fresh_row(sandbox, |row| {
                        let (fx, host) = opened(row);
                        plant(&fx, &[rollup(&runs)], None, Some(&classic(&["evidence"])));
                        let error = with_completion_clock(|| {
                            if route == "pr_complete" {
                                return finish(&fx, &host, 60);
                            }
                            let mut owner = accepted_landing(&fx, host);
                            owner.context.owed_hosted_checks.clear();
                            execute_deterministic_action(
                                &owner,
                                route,
                                &json!({}),
                                &json!({
                                    "handoff_id": "accepted-fixture",
                                    "run_id": RUN_ID,
                                    "max_wait_seconds": 60,
                                }),
                                false,
                                &HashMap::new(),
                                None,
                            )
                        })
                        .expect_err(&case)
                        .to_string();
                        assert!(fx.merge_requests().is_empty(), "{case}: {error}");
                        assert!(
                            error.contains("required check 'evidence' failed"),
                            "{case}: {error}"
                        );
                        assert!(
                            explains.is_some() || !error.contains("workflow run"),
                            "{case}: {error}"
                        );
                        let Some((failed, passed)) = explains else {
                            return;
                        };
                        for part in [
                            format!("required check 'evidence' failed in workflow run {failed} "),
                            format!("workflow run {passed} passed it on the same head"),
                            "cannot tell which pull request and base that run tested".to_string(),
                            "push a new commit".to_string(),
                        ] {
                            assert!(error.contains(&part), "{case}: {part:?} in {error}");
                        }
                    });
                }
            }
        },
    );
}
