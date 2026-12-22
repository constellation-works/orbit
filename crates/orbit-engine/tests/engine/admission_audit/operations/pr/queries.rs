use orbit_engine::run_private_vcs_operation as run_private_operation;
use serde_json::json;
use std::fs;

use super::test_support::{read_count, shell_quote, with_named_stub_path, write_executable};

const ROLLUP_HEAD: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

#[test]
fn reviewed_merge_reports_only_the_unsent_handshake_when_requested() {
    with_named_stub_path(
        "merge handshake",
        concat!(
            module_path!(),
            "::reviewed_merge_reports_only_the_unsent_handshake_when_requested"
        ),
        |fixture| {
            let failure = fixture.join("failure");
            write_executable(
                &fixture.join("bin/gh"),
                &format!("#!/bin/sh\ncat {} >&2\nexit 1\n", shell_quote(&failure)),
            );
            let mut input = json!({
                "pr": "42", "workspace_path": fixture, "strategy": "rebase",
                "reviewed_head_sha": ROLLUP_HEAD, "report_merge_not_sent": true,
            });
            let diagnostic = concat!(
                "Put \"https://api.github.com/repos/a/b/pulls/42/merge\": ",
                "net/http: TLS handshake timeout"
            );
            fs::write(&failure, diagnostic).unwrap();
            let response =
                run_private_operation(&orbit_common::Env::capture(), "pr.merge", &input).unwrap();
            assert_eq!(response["merge_not_sent"], diagnostic);
            input["report_merge_not_sent"] = json!(false);
            assert!(
                run_private_operation(&orbit_common::Env::capture(), "pr.merge", &input).is_err()
            );
            input["report_merge_not_sent"] = json!(true);
            for message in [
                "Put \"https://api.github.com/repos/a/b/pulls/42/merge\": context deadline exceeded",
                "gh: Internal Server Error (HTTP 500)",
                concat!(
                    "Put \"https://api.github.com/repos/a/b/pulls/43/merge\": ",
                    "net/http: TLS handshake timeout"
                ),
                concat!(
                    "Put \"https://api.github.com/repos/a/b/pulls/42/merge\": ",
                    "net/http: TLS handshake timeout\nextra"
                ),
            ] {
                fs::write(&failure, message).unwrap();
                assert!(
                    run_private_operation(&orbit_common::Env::capture(), "pr.merge", &input)
                        .is_err(),
                    "{message}"
                );
            }
        },
    );
}

// The root's name carries a space and an apostrophe, both valid in a TMPDIR, so
// each path the stub interpolates must survive shell word splitting and quoting.
#[test]
fn pr_status_retries_the_landed_run_graphql_failure_and_stops_on_permanent_errors() {
    with_named_stub_path(
        "pr stub spaced's",
        concat!(
            module_path!(),
            "::pr_status_retries_the_landed_run_graphql_failure_and_stops_on_permanent_errors"
        ),
        |fixture| {
            let bin = fixture.join("bin");
            let count_file = fixture.join("count");
            let failure_file = fixture.join("failure");
            let gh = bin.join("gh");
            write_executable(
                &gh,
                &format!(
                    "#!/bin/sh\n\
                 count=0\n\
                 if [ -f {} ]; then count=$(cat {}); fi\n\
                 count=$((count + 1))\n\
                 printf '%s\\n' \"$count\" > {}\n\
                 if [ -f {} ]; then cat {} >&2; exit 1; fi\n\
                 if [ \"$count\" -eq 1 ]; then\n\
                   printf '%s\\n' 'GraphQL: Something went wrong while executing your query on 2026-10-06T19:28:45Z. Please include D10C when reporting this issue.' >&2\n\
                   exit 1\n\
                 fi\n\
                 printf '%s\\n' '{{\"number\":123,\"state\":\"MERGED\"}}'\n",
                    shell_quote(&count_file),
                    shell_quote(&count_file),
                    shell_quote(&count_file),
                    shell_quote(&failure_file),
                    shell_quote(&failure_file),
                ),
            );
            let input = json!({"pr": "123", "workspace_path": fixture});

            let recovered =
                run_private_operation(&orbit_common::Env::capture(), "pr.status", &input)
                    .expect("PR status should recover after the transient GraphQL error");
            assert_eq!(
                recovered,
                json!({"pull_request":{"number":123,"state":"MERGED"}})
            );
            assert_eq!(
                read_count(&count_file),
                2,
                "the transient failure retries once"
            );

            for (message, label) in [
                ("HTTP 401: Bad credentials", "auth"),
                ("unknown head: refs/heads/missing", "unknown head"),
                (
                    "invalid selector: expected a PR number or URL",
                    "invalid selector",
                ),
            ] {
                fs::write(&count_file, "0").expect("reset call count");
                fs::write(&failure_file, message).expect("write permanent failure");
                let error =
                    run_private_operation(&orbit_common::Env::capture(), "pr.status", &input)
                        .expect_err("permanent lookup failures must not be retried");
                assert!(error.to_string().contains(message), "{label}: {error}");
                assert_eq!(
                    read_count(&count_file),
                    1,
                    "{label} fails on the first attempt"
                );
            }
        },
    );
}

#[test]
fn required_checks_retries_unprefixed_graphql_failure_and_keeps_deadline_failure_typed() {
    with_named_stub_path(
        "required checks unprefixed outage",
        concat!(
            module_path!(),
            "::required_checks_retries_unprefixed_graphql_failure_and_keeps_deadline_failure_typed"
        ),
        |fixture| {
            let bin = fixture.join("bin");
            let count_file = fixture.join("count");
            let failure_file = fixture.join("failure");
            let gh = bin.join("gh");
            write_executable(
                &gh,
                &format!(
                    "#!/bin/sh\n\
                     [ \"$1\" = --warm-up ] && exit 0\n\
                     [ \"$*\" = 'api rate_limit' ] && {{ printf '{{}}\\n'; exit 0; }}\n\
                     count=0\n\
                     if [ -f {} ]; then count=$(cat {}); fi\n\
                     count=$((count + 1))\n\
                     printf '%s\\n' \"$count\" > {}\n\
                     if [ -f {} ]; then cat {} >&2; exit 1; fi\n\
                     if [ \"$count\" -eq 1 ]; then\n\
                       printf '%s\\n' 'gh: Something went wrong while executing your query on 2026-11-25T04:40:48Z. Please include RQ123 when reporting this issue.' >&2\n\
                       exit 1\n\
                     fi\n\
                     printf '%s\\n' '{{\"data\":{{\"repository\":{{\"pullRequest\":{{\"headRefOid\":\"abc123\"}}}}}}}}'\n",
                    shell_quote(&count_file),
                    shell_quote(&count_file),
                    shell_quote(&count_file),
                    shell_quote(&failure_file),
                    shell_quote(&failure_file),
                ),
            );
            let input = json!({"pr": "123", "workspace_path": fixture});

            let recovered =
                run_private_operation(&orbit_common::Env::capture(), "pr.required_checks", &input)
                    .expect(
                        "required-check observation recovers after the unprefixed provider error",
                    );
            assert_eq!(recovered, json!({"pull_request":{"headRefOid":"abc123"}}));
            assert_eq!(
                read_count(&count_file),
                2,
                "the bounded retry recovers once"
            );

            fs::write(&count_file, "0").expect("reset call count");
            fs::write(
                &failure_file,
                "gh: Something went wrong while executing your query on 2026-11-25T04:40:48Z. Please include RQ123 when reporting this issue.\n",
            )
            .expect("write the unprefixed provider diagnostic");
            let now_ms = u64::try_from(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .expect("system clock is after the epoch")
                    .as_millis(),
            )
            .expect("current milliseconds fit in u64");
            let deadline_ms = now_ms + 30_000;
            let error = run_private_operation(
                &orbit_common::Env::capture(),
                "pr.required_checks",
                &json!({"pr": "123", "workspace_path": fixture, "deadline_ms": deadline_ms}),
            )
            .expect_err("deadline-bound observation leaves retry policy to its caller");
            let failure = error
                .private_vcs_failure()
                .expect("provider observation failure remains typed");
            assert_eq!(
                failure.class,
                orbit_common::PrivateVcsFailureClass::TransientObservation
            );
            assert_eq!(
                read_count(&count_file),
                1,
                "deadline-bound reads preserve the single-read policy"
            );

            fs::write(&count_file, "0").expect("reset call count");
            let exhausted =
                run_private_operation(&orbit_common::Env::capture(), "pr.required_checks", &input)
                    .expect_err("an exhausted observation cannot provide check evidence");
            assert_eq!(
                exhausted
                    .private_vcs_failure()
                    .expect("exhausted provider error remains typed")
                    .class,
                orbit_common::PrivateVcsFailureClass::TransientObservation
            );
            assert_eq!(
                read_count(&count_file),
                3,
                "the unprefixed provider diagnostic uses the existing bounded attempts"
            );

            fs::write(&count_file, "0").expect("reset call count");
            fs::write(&failure_file, "HTTP 401: Bad credentials\n")
                .expect("write a permanent authentication failure");
            let permanent =
                run_private_operation(&orbit_common::Env::capture(), "pr.required_checks", &input)
                    .expect_err("permanent authentication failures do not provide check evidence");
            assert_eq!(
                permanent
                    .private_vcs_failure()
                    .expect("permanent provider error remains typed")
                    .class,
                orbit_common::PrivateVcsFailureClass::Credential
            );
            assert_eq!(read_count(&count_file), 1, "auth failure is not retried");

            fs::write(&count_file, "0").expect("reset call count");
            let invalid = run_private_operation(
                &orbit_common::Env::capture(),
                "pr.required_checks",
                &json!({"pr": "not-a-pr", "workspace_path": fixture}),
            )
            .expect_err("an invalid PR selector is refused before querying GitHub");
            assert!(
                invalid
                    .to_string()
                    .contains("invalid private automation VCS PR selector")
            );
            assert_eq!(read_count(&count_file), 0, "invalid selector ran no read");
        },
    );
}

/// `gh pr view` no longer asks for the rollup. A separate paged query supplies
/// it, REST supplies it when GitHub's executor faults, and a transport outage
/// stays a transient observation.
#[test]
fn pr_status_reads_the_rollup_apart_from_the_pr_view_document() {
    with_named_stub_path(
        "pr status rollup",
        concat!(
            module_path!(),
            "::pr_status_reads_the_rollup_apart_from_the_pr_view_document"
        ),
        |fixture| {
            let log = fixture.join("calls");
            let fields = fixture.join("fields");
            let queries = fixture.join("queries");
            let documents = fixture.join("documents");
            let view_path = fixture.join("view.json");
            let page1 = fixture.join("page1.json");
            let page2 = fixture.join("page2.json");
            let fail = fixture.join("graphql-fail");
            let runs = fixture.join("runs.json");
            let checks = fixture.join("checks.json");
            let statuses = fixture.join("statuses.json");
            write_executable(
                &fixture.join("bin").join("gh"),
                &format!(
                    "#!/bin/sh\n\
                     set -eu\n\
                     log={log}\n\
                     fields={fields}\n\
                     queries={queries}\n\
                     documents={documents}\n\
                     view={view}\n\
                     page1={page1}\n\
                     page2={page2}\n\
                     fail={fail}\n\
                     runs={runs}\n\
                     checks={checks}\n\
                     statuses={statuses}\n\
                     kind=other\n\
                     if [ \"$1 $2\" = \"pr view\" ]; then\n\
                       kind=view\n\
                       printf '%s\\n' \"$5\" > \"$fields\"\n\
                     elif [ \"$1 $2\" = \"api graphql\" ]; then\n\
                       kind=graphql\n\
                       printf '%s\\n' \"$*\" >> \"$queries\"\n\
                       for arg in \"$@\"; do case \"$arg\" in query=*) printf '%s\\n' \"${{arg#query=}}\" >> \"$documents\" ;; esac; done\n\
                     elif [ \"$1\" = api ]; then\n\
                       case \"$2\" in\n\
                         *actions/runs*) kind=actions ;;\n\
                         *check-runs*) kind=check-runs ;;\n\
                         */status?per_page*) kind=commit-status ;;\n\
                       esac\n\
                     fi\n\
                     printf '%s\\n' \"$kind\" >> \"$log\"\n\
                     case \"$kind\" in\n\
                       view) cat \"$view\" ;;\n\
                       graphql)\n\
                         if [ -f \"$fail\" ]; then cat \"$fail\" >&2; exit 1; fi\n\
                         if printf '%s\\n' \"$*\" | grep -q 'cursor='; then cat \"$page2\"; else cat \"$page1\"; fi ;;\n\
                       actions) cat \"$runs\" ;;\n\
                       check-runs) cat \"$checks\" ;;\n\
                       commit-status) cat \"$statuses\" ;;\n\
                       *) echo \"unexpected gh $*\" >&2; exit 1 ;;\n\
                     esac\n",
                    log = shell_quote(&log),
                    fields = shell_quote(&fields),
                    queries = shell_quote(&queries),
                    documents = shell_quote(&documents),
                    view = shell_quote(&view_path),
                    page1 = shell_quote(&page1),
                    page2 = shell_quote(&page2),
                    fail = shell_quote(&fail),
                    runs = shell_quote(&runs),
                    checks = shell_quote(&checks),
                    statuses = shell_quote(&statuses),
                ),
            );
            let reset = |paths: &[&std::path::PathBuf]| {
                for path in paths {
                    if path.exists() {
                        fs::remove_file(path).expect("reset fixture file");
                    }
                }
            };
            let calls = |path: &std::path::Path| -> Vec<String> {
                fs::read_to_string(path)
                    .unwrap_or_default()
                    .lines()
                    .map(str::to_string)
                    .collect()
            };
            let count = |rows: &[String], kind: &str| {
                rows.iter().filter(|row| row.as_str() == kind).count()
            };
            let input = |deadline: bool| {
                let mut value = json!({
                    "pr": "https://github.com/owner/repository/pull/123",
                    "workspace_path": fixture,
                });
                if deadline {
                    let now_ms = u64::try_from(
                        std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .expect("system clock is after the epoch")
                            .as_millis(),
                    )
                    .expect("current milliseconds fit in u64");
                    value["deadline_ms"] = json!(now_ms + 30_000);
                }
                value
            };
            let read = |deadline: bool| {
                run_private_operation(&orbit_common::Env::capture(), "pr.status", &input(deadline))
            };
            let write_json = |path: &std::path::Path, value: serde_json::Value| {
                fs::write(path, value.to_string()).expect("write fixture json");
            };
            let open_view = json!({
                "number": 123,
                "state": "OPEN",
                "mergeStateStatus": "BLOCKED",
                "headRefOid": ROLLUP_HEAD,
            });
            let check = |name: &str, workflow: &str| {
                json!({
                    "__typename": "CheckRun",
                    "name": name,
                    "status": "COMPLETED",
                    "conclusion": "SUCCESS",
                    "checkSuite": {"workflowRun": {"workflow": {"name": workflow}}},
                })
            };
            let page = |nodes: serde_json::Value, has_next: bool, cursor: Option<&str>| {
                json!({"data":{"repository":{"pullRequest":{
                    "headRefOid": ROLLUP_HEAD,
                    "commits": {"nodes": [{"commit": {
                        "oid": ROLLUP_HEAD,
                        "statusCheckRollup": {"contexts": {
                            "pageInfo": {"hasNextPage": has_next, "endCursor": cursor},
                            "nodes": nodes,
                        }}
                    }}]}
                }}}})
            };
            let rest_runs = json!({
                "total_count": 1,
                "workflow_runs": [{
                    "name": "CI",
                    "head_sha": ROLLUP_HEAD,
                    "check_suite_id": 9,
                }]
            });
            write_json(&runs, rest_runs.clone());
            let rest_checks = json!({
                "total_count": 1,
                "check_runs": [{
                    "name": "ci",
                    "status": "completed",
                    "conclusion": "success",
                    "head_sha": ROLLUP_HEAD,
                    "check_suite": {"id": 9},
                }]
            });
            write_json(&checks, rest_checks.clone());
            write_json(
                &statuses,
                json!({
                    "sha": ROLLUP_HEAD,
                    "total_count": 1,
                    "statuses": [{"context": "lint", "state": "pending"}]
                }),
            );
            let rest_rollup = json!([
                {
                    "__typename": "CheckRun",
                    "name": "ci",
                    "status": "COMPLETED",
                    "conclusion": "SUCCESS",
                    "workflowName": "CI",
                },
                {"__typename": "StatusContext", "context": "lint", "state": "PENDING"},
            ]);
            let traces = [&log, &fields, &queries, &documents, &fail];

            write_json(&view_path, open_view.clone());
            let build = check("build", "Build");
            write_json(&page1, page(json!([build]), true, Some("cursor-2")));
            write_json(
                &page2,
                page(
                    json!([{"__typename": "StatusContext", "context": "lint", "state": "PENDING"}]),
                    false,
                    None,
                ),
            );
            let paged = read(false).expect("paged rollup query");
            assert_eq!(
                paged["pull_request"]["statusCheckRollup"],
                json!([
                    {
                        "__typename": "CheckRun",
                        "name": "build",
                        "status": "COMPLETED",
                        "conclusion": "SUCCESS",
                        "workflowName": "Build",
                    },
                    {"__typename": "StatusContext", "context": "lint", "state": "PENDING"},
                ])
            );
            let requested = fs::read_to_string(&fields).expect("recorded pr view fields");
            assert!(
                !requested.contains("statusCheckRollup"),
                "pr view must not request the rollup: {requested}"
            );
            assert!(requested.contains("mergeStateStatus"), "{requested}");
            let submitted = fs::read_to_string(&documents).expect("recorded query documents");
            let submitted: Vec<_> = submitted.lines().collect();
            assert_eq!(submitted.len(), 2, "{submitted:?}");
            for document in &submitted {
                if let Err(fault) = graphql_syntax_fault(document) {
                    panic!("submitted query is not valid GraphQL ({fault}): {document}");
                }
            }
            let recorded = fs::read_to_string(&queries).expect("recorded graphql");
            let recorded: Vec<_> = recorded.lines().collect();
            assert_eq!(recorded.len(), 2, "{recorded:?}");
            assert!(
                recorded[0].contains("query=query prStatusRollup"),
                "{recorded:?}"
            );
            assert!(recorded[0].contains("contexts(first:20)"), "{recorded:?}");
            assert!(recorded[0].contains("pr=123"), "{recorded:?}");
            assert!(recorded[0].contains("owner={owner}"), "{recorded:?}");
            assert!(!recorded[0].contains("cursor="), "{recorded:?}");
            assert!(recorded[1].contains("after:$cursor"), "{recorded:?}");
            assert!(recorded[1].contains("cursor=cursor-2"), "{recorded:?}");
            let rows = calls(&log);
            assert_eq!(count(&rows, "view"), 1);
            assert_eq!(
                count(&rows, "check-runs"),
                0,
                "a complete graphql rollup skips REST"
            );

            // A failure and a newer pass of one check, on separate pages.
            reset(&traces);
            let rerun = |suite: u64, started: &str, conclusion: &str| {
                let mut node = check("build", "Build");
                node["conclusion"] = json!(conclusion);
                node["startedAt"] = json!(started);
                node["checkSuite"] = json!({
                    "databaseId": suite,
                    "app": {"databaseId": 1},
                    "workflowRun": {
                        "event": "pull_request",
                        "workflow": {"databaseId": 7, "name": "Build"},
                    },
                });
                node
            };
            let failed = rerun(1, "2026-12-19T05:13:00Z", "FAILURE");
            let passed = rerun(2, "2026-12-19T05:19:00Z", "SUCCESS");
            write_json(&page1, page(json!([failed]), true, Some("cursor-2")));
            write_json(&page2, page(json!([passed]), false, None));
            let rerun = read(false).expect("rollup with a rerun");
            assert_eq!(
                rerun["pull_request"]["statusCheckRollup"],
                json!([{
                    "__typename": "CheckRun",
                    "name": "build",
                    "status": "COMPLETED",
                    "conclusion": "SUCCESS",
                    "workflowName": "Build",
                }])
            );

            reset(&traces);
            write_json(
                &page1,
                json!({"data":{"repository":{"pullRequest":{
                    "headRefOid": ROLLUP_HEAD,
                    "commits": {"nodes": [{"commit": {
                        "oid": ROLLUP_HEAD,
                        "statusCheckRollup": null
                    }}]}
                }}}}),
            );
            let absent = read(false).expect("null rollup");
            assert!(absent["pull_request"]["statusCheckRollup"].is_null());
            assert_eq!(count(&calls(&log), "graphql"), 1);
            assert_eq!(count(&calls(&log), "check-runs"), 0);

            reset(&traces);
            let mut present = open_view.clone();
            present["statusCheckRollup"] = json!([{"name": "already"}]);
            write_json(&view_path, present);
            let kept = read(false).expect("view that already carries the rollup");
            assert_eq!(
                kept["pull_request"]["statusCheckRollup"],
                json!([{"name": "already"}])
            );
            assert!(!queries.exists(), "an answered rollup is not read again");

            reset(&traces);
            write_json(&view_path, open_view.clone());
            write_json(&page1, open_view.clone());
            let echoed = read(false).expect("stand-in that repeats the view");
            assert!(echoed["pull_request"].get("statusCheckRollup").is_none());
            assert_eq!(count(&calls(&log), "graphql"), 1);
            assert_eq!(count(&calls(&log), "check-runs"), 0);

            reset(&traces);
            fs::write(
                &fail,
                "GraphQL: Something went wrong while executing your query on 2026-10-06T19:28:45Z. Please include D10C when reporting this issue.\n",
            )
            .expect("graphql executor fault");
            let recovered = read(false).expect("REST fallback after the executor fault");
            assert_eq!(recovered["pull_request"]["statusCheckRollup"], rest_rollup);
            assert_eq!(
                count(&calls(&log), "graphql"),
                3,
                "the fault stays transient"
            );
            assert_eq!(count(&calls(&log), "actions"), 1);
            assert_eq!(count(&calls(&log), "check-runs"), 1);
            assert_eq!(count(&calls(&log), "commit-status"), 1);

            reset(&traces);
            let fault = concat!(
                "Something went wrong while executing your query. ",
                "Please include BODY1 when reporting this issue.",
            );
            write_json(&page1, json!({"errors":[{"message": fault}]}));
            let from_body = read(false).expect("REST fallback after a fault in the body");
            assert_eq!(from_body["pull_request"]["statusCheckRollup"], rest_rollup);
            assert_eq!(
                count(&calls(&log), "graphql"),
                1,
                "an exit-0 fault is not retried"
            );

            // The REST checks name no workflow run. Only a complete run listing
            // lets a newer pass replace a failure, and an incomplete one is no
            // reason to refuse the read.
            let rest_run = |suite: u64, started: &str, conclusion: &str| {
                json!({"name":"build","head_sha":ROLLUP_HEAD,"app":{"id":1},
                    "check_suite":{"id":suite},"status":"completed",
                    "conclusion":conclusion,"started_at":started})
            };
            let listed = |suite: u64| {
                json!({"name":"Build","head_sha":ROLLUP_HEAD,"check_suite_id":suite,
                    "workflow_id":7,"event":"pull_request"})
            };
            for (case, first, listed_total, conclusions) in [
                ("complete", "failure", 2, vec!["SUCCESS"]),
                ("incomplete", "failure", 3, vec!["FAILURE", "SUCCESS"]),
                ("incomplete", "success", 3, vec!["SUCCESS", "SUCCESS"]),
            ] {
                reset(&traces);
                write_json(
                    &checks,
                    json!({"total_count":2,"check_runs":[
                        rest_run(1, "2026-12-19T05:13:00Z", first),
                        rest_run(2, "2026-12-19T05:19:00Z", "success")]}),
                );
                write_json(
                    &runs,
                    json!({"total_count":listed_total,"workflow_runs":[listed(1), listed(2)]}),
                );
                let answer = read(false).expect("REST rollup with a run listing");
                let rollup = answer["pull_request"]["statusCheckRollup"]
                    .as_array()
                    .expect("REST rollup");
                let standing: Vec<_> = rollup
                    .iter()
                    .filter(|entry| entry["name"] == "build")
                    .map(|entry| entry["conclusion"].as_str().expect("conclusion"))
                    .collect();
                assert_eq!(standing, conclusions, "{case} listing after a {first}");
            }
            write_json(&checks, rest_checks);
            write_json(&runs, rest_runs);

            reset(&traces);
            fs::write(
                &fail,
                "Post \"https://api.github.com/graphql\": net/http: TLS handshake timeout\n",
            )
            .expect("transport outage");
            let outage = read(false).expect_err("a transport outage is not replaced by REST");
            assert!(
                outage.to_string().contains("TLS handshake timeout"),
                "{outage}"
            );
            assert_eq!(
                outage
                    .private_vcs_failure()
                    .expect("transport outage stays a provider observation")
                    .class,
                orbit_common::PrivateVcsFailureClass::TransientObservation
            );
            assert_eq!(count(&calls(&log), "graphql"), 3);
            assert_eq!(count(&calls(&log), "check-runs"), 0);
            assert_eq!(count(&calls(&log), "actions"), 0);

            reset(&traces);
            fs::write(
                &fail,
                "Post \"https://api.github.com/graphql\": net/http: TLS handshake timeout\n",
            )
            .expect("deadline transport outage");
            let deadline_outage = read(true).expect_err("a deadline keeps the single-read outage");
            assert!(
                deadline_outage
                    .to_string()
                    .contains("TLS handshake timeout"),
                "{deadline_outage}"
            );
            assert_eq!(
                count(&calls(&log), "graphql"),
                1,
                "the deadline path does not retry"
            );
            assert_eq!(count(&calls(&log), "check-runs"), 0);

            reset(&traces);
            fs::write(
                &fail,
                "GraphQL: Something went wrong while executing your query. Please include D10C when reporting this issue.\n",
            )
            .expect("deadline executor fault");
            let deadline_rest = read(true).expect("one fault under a deadline falls back to REST");
            assert_eq!(
                deadline_rest["pull_request"]["statusCheckRollup"],
                rest_rollup
            );
            assert_eq!(count(&calls(&log), "graphql"), 1);
            assert_eq!(count(&calls(&log), "check-runs"), 1);
        },
    );
}

#[test]
fn required_checks_include_policy_reads_classic_protection_and_encoded_branch_rules() {
    with_named_stub_path(
        "required checks policy",
        concat!(
            module_path!(),
            "::required_checks_include_policy_reads_classic_protection_and_encoded_branch_rules"
        ),
        |fixture| {
            let log = fixture.join("calls");
            let documents = fixture.join("documents");
            let graphql_out = fixture.join("graphql.json");
            let rules_out = fixture.join("rules.json");
            write_executable(
                &fixture.join("bin").join("gh"),
                &format!(
                    "#!/bin/sh\n\
                     set -eu\n\
                     [ \"$1\" = --warm-up ] && exit 0\n\
                     [ \"$*\" = 'api rate_limit' ] && {{ printf '{{}}\\n'; exit 0; }}\n\
                     printf '%s\\n' \"$*\" >> {log}\n\
                     if [ \"$1 $2\" = \"api graphql\" ]; then\n\
                       for arg in \"$@\"; do case \"$arg\" in query=*) printf '%s\\n' \"${{arg#query=}}\" >> {documents} ;; esac; done\n\
                       cat {graphql_out}\n\
                     elif [ \"${{2%/protection}}\" != \"$2\" ]; then\n\
                       echo 'gh: Branch not protected (HTTP 404)' >&2; exit 1\n\
                     else\n\
                       cat {rules_out}\n\
                     fi\n",
                    log = shell_quote(&log),
                    documents = shell_quote(&documents),
                    graphql_out = shell_quote(&graphql_out),
                    rules_out = shell_quote(&rules_out),
                ),
            );
            fs::write(
                &graphql_out,
                serde_json::to_vec(&json!({
                    "data": {
                        "repository": {
                            "pullRequest": {
                                "headRefOid": ROLLUP_HEAD,
                                "baseRefName": "release/1.0",
                                "baseRef": {
                                    "branchProtectionRule": {
                                        "requiredStatusChecks": [
                                            {"context": "Build", "app": {"databaseId": 1}}
                                        ]
                                    }
                                }
                            }
                        }
                    }
                }))
                .unwrap(),
            )
            .unwrap();
            fs::write(
                &rules_out,
                serde_json::to_vec(&json!([{
                    "type": "required_status_checks",
                    "parameters": {
                        "required_status_checks": [{"context": "Test", "integration_id": 1}]
                    }
                }]))
                .unwrap(),
            )
            .unwrap();
            let got = run_private_operation(
                &orbit_common::Env::capture(),
                "pr.required_checks",
                &json!({
                    "pr": "123",
                    "workspace_path": fixture,
                    "include_policy": true,
                    "include_base": true,
                }),
            )
            .expect("include_policy reads classic rule and branch rulesets");
            assert_eq!(got["pull_request"]["baseRefName"], "release/1.0");
            assert_eq!(got["effective_rules"][0]["type"], "required_status_checks");
            assert_eq!(got["classic_protection"], json!({"absent": true}));
            let doc = fs::read_to_string(&documents).unwrap();
            assert_eq!(graphql_syntax_fault(doc.trim()), Ok(()), "{doc}");
            let calls = fs::read_to_string(&log).unwrap();
            assert!(
                calls.contains("repos/{owner}/{repo}/rules/branches/release%2F1.0?per_page=100"),
                "{calls}"
            );
            assert!(
                calls.contains("repos/{owner}/{repo}/branches/release%2F1.0/protection"),
                "{calls}"
            );

            // When baseRef is null (deleted base branch), rules/branches is skipped.
            fs::write(&log, "").unwrap();
            fs::write(
                &graphql_out,
                serde_json::to_vec(&json!({
                    "data": {
                        "repository": {
                            "pullRequest": {
                                "headRefOid": ROLLUP_HEAD,
                                "baseRefName": "deleted/branch",
                                "baseRef": null
                            }
                        }
                    }
                }))
                .unwrap(),
            )
            .unwrap();
            let deleted = run_private_operation(
                &orbit_common::Env::capture(),
                "pr.required_checks",
                &json!({"pr": "123", "workspace_path": fixture, "include_policy": true}),
            )
            .expect("deleted baseRef returns pull_request without calling rules/branches");
            assert!(deleted.get("effective_rules").is_none());
            assert_eq!(fs::read_to_string(&log).unwrap().lines().count(), 1);
        },
    );
}

/// Reject a GraphQL document with unbalanced or empty delimiters, an unclosed
/// string, or a missing operation. It checks syntax only: names and types are
/// the provider's concern.
fn graphql_syntax_fault(document: &str) -> Result<(), String> {
    let mut stack: Vec<char> = Vec::new();
    let mut chars = document.chars().peekable();
    let mut previous_significant: Option<char> = None;
    let mut selections = 0usize;
    while let Some(ch) = chars.next() {
        match ch {
            '#' => {
                for next in chars.by_ref() {
                    if next == '\n' {
                        break;
                    }
                }
                continue;
            }
            '"' => loop {
                match chars.next() {
                    Some('\\') => {
                        chars.next();
                    }
                    Some('"') => break,
                    Some(_) => {}
                    None => return Err("unterminated string".to_string()),
                }
            },
            '{' => {
                if previous_significant == Some('{') {
                    return Err("selection set opens without a field".to_string());
                }
                stack.push('}');
                selections += 1;
            }
            '(' => stack.push(')'),
            '[' => stack.push(']'),
            '}' | ')' | ']' => {
                if ch == '}' && previous_significant == Some('{') {
                    return Err("empty selection set".to_string());
                }
                match stack.pop() {
                    Some(expected) if expected == ch => {}
                    Some(expected) => return Err(format!("expected `{expected}`, found `{ch}`")),
                    None => return Err(format!("unmatched `{ch}`")),
                }
            }
            _ => {}
        }
        if !ch.is_whitespace() && ch != ',' {
            previous_significant = Some(ch);
        }
    }
    if let Some(expected) = stack.last() {
        return Err(format!("document ends before closing `{expected}`"));
    }
    if selections == 0 {
        return Err("no selection set".to_string());
    }
    Ok(())
}

#[test]
fn graphql_syntax_check_rejects_incomplete_documents() {
    assert!(graphql_syntax_fault("query q($a:Int!){a(x:$a){b c{d}}}").is_ok());
    assert!(graphql_syntax_fault("query q{a{b}").is_err());
    assert!(graphql_syntax_fault("query q{a{b}}}").is_err());
    assert!(graphql_syntax_fault("query q(a:Int{a}").is_err());
    assert!(graphql_syntax_fault("query q{a{}}").is_err());
    assert!(graphql_syntax_fault("query q").is_err());
    assert!(graphql_syntax_fault("query q{a(x:\"{\"){b}}").is_ok());
}
