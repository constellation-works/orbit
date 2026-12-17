//! A hosted job the before-landing review owed the pull request's own checks
//! must report an explicit success on the reviewed head before
//! `pr_complete` merges it, although branch protection accepts a skipped or
//! neutral required check [ORB-34907].

use super::*;

fn owed_input(fx: &Fixture, owed: &[&str]) -> Value {
    let mut input = fx.complete_input();
    input["landing_reviewed_head_sha"] = json!(fx.candidate);
    input["landing_owed_hosted_checks"] = json!(owed);
    // One observation: a head that is not ready ends the wait at once.
    input["max_wait_seconds"] = json!(0);
    input
}

/// The required-check read of the candidate with one required `test` run
/// concluding `conclusion` and no failed run of any check on the head, the
/// history that lets branch protection's skipped result merge.
fn never_failed_required_test(fx: &Fixture, conclusion: &str) -> Value {
    json!({"data":{"repository":{
        "pullRequest":{"headRefOid":fx.candidate,"commits":{"nodes":[{"commit":{
            "oid":fx.candidate,"statusCheckRollup":{"contexts":{
                "pageInfo":{"hasNextPage":false},"nodes":[{
                    "name":"test","isRequired":true,"status":"COMPLETED","conclusion":conclusion,
                    "checkSuite":{"app":{"databaseId":1},"workflowRun":null}
                }]
            }},
            "checkSuites":{"pageInfo":{"hasNextPage":false},"nodes":[{
                "app":{"databaseId":1},"workflowRun":null,"checkRuns":{
                "pageInfo":{"hasNextPage":false},"nodes":[]
            }}]}
        }}]}}
    }}})
}

#[test]
fn a_skipped_or_neutral_owed_check_keeps_the_reviewed_head_unmerged_until_it_succeeds() {
    isolated(
        "owed_hosted_check::a_skipped_or_neutral_owed_check_keeps_the_reviewed_head_unmerged_until_it_succeeds",
        |sandbox| {
            // (check state, owed, merges): the forge reports every head
            // mergeable; only an explicit success on an owed job lets it land.
            for (state, owed, merges) in [
                ("skipped", &["test"][..], false),
                ("neutral", &["test"][..], false),
                ("pending", &["test"][..], false),
                ("success", &["test"][..], true),
                // No owed obligation: branch protection keeps its semantics.
                ("skipped", &[][..], true),
                ("neutral", &[][..], true),
            ] {
                let case = format!("{state} owing {owed:?}");
                in_fresh_row(sandbox, |row| {
                    let (fx, host) = fx_host(row);
                    fx.script_checks(&[state]);
                    if state != "pending" {
                        fx.write_forge(
                            "required-policy",
                            never_failed_required_test(&fx, &state.to_uppercase()).to_string(),
                        );
                    }
                    open_for_completion(&fx, &host);
                    let result = action(&host, "pr_complete", &owed_input(&fx, owed));
                    if merges {
                        let result = result.unwrap_or_else(|error| panic!("{case}: {error}"));
                        assert_eq!(result["merge"]["merged"], true, "{case}: {result}");
                        assert_eq!(fx.merge_requests().len(), 1, "{case}");
                    } else {
                        let error = result.expect_err(&case).to_string();
                        assert!(error.contains("timed out"), "{case}: {error}");
                        if state != "pending" {
                            // The provider says mergeable; the owed job's own
                            // result is what holds the head.
                            assert!(
                                error.contains("without an explicit success: test"),
                                "{case}: {error}"
                            );
                        }
                        assert!(fx.merge_requests().is_empty(), "{case}: nothing merged");
                        assert_eq!(host.status(TASK_ID), TaskStatus::Review, "{case}");
                    }
                });
            }
        },
    );
}
