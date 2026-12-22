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

const UBUNTU: &str = "ci (ubuntu-latest)";

const MACOS: &str = "ci (macos-latest)";

/// GitHub Actions, the app behind every run these cases report by default.
const ACTIONS: u64 = 15368;

/// Where a check run names the event that triggered its workflow.
const EVENT: &str = "/checkSuite/workflowRun/event";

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
                ("advance", "moved from"),
                ("policy", "changed its required-check policy"),
            ] {
                let (fx, host) = opened(sandbox);
                plant(&fx, std::slice::from_ref(&passed), None, Some(&protection));
                fx.write_forge("move-base", case);
                let error = finish(&fx, &host, 30).expect_err(case);
                let needles = ["delivery_evidence_stale", needle, "no merge was sent"];
                if case == "advance" {
                    // The substitute itself advanced the base, so only the
                    // merge request and the refusal show nothing landed.
                    let message = error.to_string();
                    for needle in needles {
                        assert!(message.contains(needle), "{case}: {needle:?} in {message}");
                    }
                } else {
                    expect_refusal(&fx, &host, &error, &needles, case);
                }
                assert!(
                    !fx.forge.join("merge-requests").exists(),
                    "{case}: no merge request was sent"
                );
            }

            let (fx, host) = opened(sandbox);
            plant(&fx, std::slice::from_ref(&passed), None, Some(&protection));
            let completed =
                finish(&fx, &host, 30).unwrap_or_else(|error| panic!("unchanged base: {error}"));
            expect_landed(&fx, &host, &completed, "unchanged base");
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

/// A required `evidence` run by the Actions app's workflow 7 for a
/// `pull_request` event, in check suite `suite`, started at minute `minute`.
fn evidence(suite: u64, minute: u32, status: &str, conclusion: &str) -> Value {
    json!({
        "__typename": "CheckRun",
        "name": "evidence",
        "status": status,
        "conclusion": conclusion,
        "startedAt": format!("2026-12-19T05:{minute:02}:00Z"),
        "isRequired": true,
        "checkSuite": {
            "databaseId": suite,
            "app": {"databaseId": ACTIONS},
            "workflowRun": {
                "event": "pull_request",
                "workflow": {"databaseId": 7, "name": "Test evidence"},
            },
        },
    })
}

/// `run` with the value at `pointer` replaced.
fn altered(mut run: Value, pointer: &str, value: Value) -> Value {
    *run.pointer_mut(pointer).expect(pointer) = value;
    run
}

/// Completes one head whose required `evidence` check reports `runs`, through
/// `pr_complete` and then owner landing, and asserts each lands exactly when
/// `lands`. `arrange` changes the planted forge. Only logical waits spend the
/// deadline, so a slow host cannot turn a landing into a refusal.
fn assert_both_routes(
    sandbox: &Path,
    case: &str,
    runs: &[Value],
    lands: bool,
    arrange: impl Fn(&Fixture),
) {
    for route in ["pr_complete", "handoff_land"] {
        let case = format!("{case} through {route}");
        in_fresh_row(sandbox, |row| {
            let (fx, host) = opened(row);
            plant(&fx, &[rollup(runs)], None, Some(&classic(&["evidence"])));
            arrange(&fx);
            let result = with_completion_clock(|| {
                if route == "pr_complete" {
                    return finish(&fx, &host, 1);
                }
                let mut owner = accepted_landing(&fx, host);
                owner.context.owed_hosted_checks.clear();
                execute_deterministic_action(
                    &owner,
                    route,
                    &json!({}),
                    &json!({"handoff_id":"accepted-fixture","run_id":RUN_ID,"max_wait_seconds":1}),
                    false,
                    &HashMap::new(),
                    None,
                )
            });
            assert_eq!(result.is_ok(), lands, "{case}: {result:?}");
            assert_eq!(
                fx.merge_requests().len(),
                usize::from(lands),
                "{case}: {result:?}"
            );
            if let Err(error) = result {
                let message = error.to_string();
                assert!(
                    [
                        "evidence",
                        "required-check",
                        "check rollup",
                        "timed out",
                        "did not reach a merged state"
                    ]
                    .iter()
                    .any(|needle| message.contains(needle)),
                    "{case}: the refusal names the check evidence: {message}"
                );
            }
        });
    }
}

#[test]
fn a_newer_pass_of_the_same_required_check_replaces_its_failure() {
    isolated(
        "configured_gate::a_newer_pass_of_the_same_required_check_replaces_its_failure",
        |sandbox| {
            let failed = evidence(1, 13, "COMPLETED", "FAILURE");
            let passed = evidence(2, 19, "COMPLETED", "SUCCESS");
            let pushed = altered(
                evidence(3, 15, "COMPLETED", "SUCCESS"),
                EVENT,
                json!("push"),
            );
            for (case, runs) in [
                ("failed then passed", vec![failed.clone(), passed.clone()]),
                (
                    "newest reported first",
                    vec![passed.clone(), failed.clone()],
                ),
                (
                    "failed, then passed for each event",
                    vec![failed.clone(), pushed, passed.clone()],
                ),
                (
                    "failed, skipped, then passed",
                    vec![failed, evidence(3, 15, "COMPLETED", "SKIPPED"), passed],
                ),
            ] {
                assert_both_routes(sandbox, case, &runs, true, |_| {});
            }
        },
    );
}

#[test]
fn a_required_failure_stands_unless_a_newer_run_of_that_check_passed() {
    isolated(
        "configured_gate::a_required_failure_stands_unless_a_newer_run_of_that_check_passed",
        |sandbox| {
            let failed = || evidence(1, 13, "COMPLETED", "FAILURE");
            let passed = || evidence(2, 19, "COMPLETED", "SUCCESS");
            let newest = |status, conclusion| vec![failed(), evidence(2, 19, status, conclusion)];
            let beside = |pointer, value| vec![failed(), altered(passed(), pointer, value)];
            for (case, runs) in [
                (
                    "another app",
                    beside("/checkSuite/app/databaseId", json!(2)),
                ),
                (
                    "another workflow",
                    beside("/checkSuite/workflowRun/workflow/databaseId", json!(8)),
                ),
                ("another event", beside(EVENT, json!("push"))),
                ("pass without an event", beside(EVENT, Value::Null)),
                (
                    "failure without an event",
                    vec![altered(failed(), EVENT, Value::Null), passed()],
                ),
                (
                    "a third run of an unknown workflow",
                    vec![
                        failed(),
                        passed(),
                        altered(
                            evidence(3, 15, "COMPLETED", "SUCCESS"),
                            "/checkSuite/workflowRun/workflow",
                            Value::Null,
                        ),
                    ],
                ),
                ("unknown app", beside("/checkSuite/app", Value::Null)),
                (
                    "unknown workflow",
                    beside("/checkSuite/workflowRun/workflow", Value::Null),
                ),
                (
                    "unknown suite",
                    beside("/checkSuite/databaseId", Value::Null),
                ),
                (
                    "one suite's sibling jobs",
                    beside("/checkSuite/databaseId", json!(1)),
                ),
                ("unnamed pass", beside("/name", Value::Null)),
                ("missing start time", beside("/startedAt", Value::Null)),
                (
                    "equal start times",
                    beside("/startedAt", failed()["startedAt"].clone()),
                ),
                (
                    "failure without a start time",
                    vec![altered(failed(), "/startedAt", Value::Null), passed()],
                ),
                (
                    "older pass, newer failure",
                    vec![
                        evidence(1, 13, "COMPLETED", "SUCCESS"),
                        evidence(2, 19, "COMPLETED", "FAILURE"),
                    ],
                ),
                ("newest pending", newest("IN_PROGRESS", "")),
                ("newest skipped", newest("COMPLETED", "SKIPPED")),
                ("newest neutral", newest("COMPLETED", "NEUTRAL")),
                ("newest cancelled", newest("COMPLETED", "CANCELLED")),
                (
                    "nothing reported",
                    vec![run("other", "COMPLETED", "SUCCESS")],
                ),
            ] {
                assert_both_routes(sandbox, case, &runs, false, |_| {});
            }

            let cleared = [failed(), passed()];
            assert_both_routes(sandbox, "another head", &cleared, false, |fx| {
                fx.write_forge("required-checks-outcomes", "stale_rollup");
            });
            assert_both_routes(sandbox, "truncated listing", &cleared, false, |fx| {
                let answer = json!({"data":{"repository":{"pullRequest":{
                    "headRefOid": fx.candidate, "baseRefName": BASE,
                    "baseRef": {"target": {"oid": fx.base_sha}},
                    "commits": {"nodes": [{"commit": {
                        "oid": fx.candidate,
                        "statusCheckRollup": {"contexts": {
                            "pageInfo": {"hasNextPage": true}, "nodes": cleared,
                        }},
                    }}]},
                }}}});
                fx.write_forge("required-policy", answer.to_string());
            });
        },
    );
}
