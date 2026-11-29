//! A requeued claim whose earlier leaf stopped only at its pull request's
//! completion resumes there: the candidate is carried without the
//! implementer and republished through the same open pull request. Every
//! other stop, and a pull request that no longer heads the carried
//! candidate, keeps its implementer route.

use super::*;

/// The re-claim's `candidate_resume` input with `candidate` fields replaced.
fn resume_with(fx: &Fixture, fields: Value) -> Value {
    let mut input = fx.resume_input();
    for (key, value) in fields.as_object().unwrap() {
        input["candidate"][key] = value.clone();
    }
    input
}

/// The outcome and repair trigger of resuming with `fields`.
fn route(fx: &Fixture, fields: Value) -> (String, Value, Value) {
    let host = Host::new(&fx.repo);
    let resumed = action(&host, "candidate_resume", &resume_with(fx, fields)).unwrap();
    (
        resumed["outcome"].as_str().unwrap().to_string(),
        resumed["repair"]["trigger"].clone(),
        resumed,
    )
}

/// The earlier claim's leaf stopped at `complete_pr` with #41 open at its
/// head. The re-claim carries the candidate without implementing, adopts the
/// published branch, and its push and `pr_open` republish through #41: the
/// task keeps one pull request.
fn a_completion_stop_resumes_at_its_open_pull_request() {
    isolated(
        "completion::a_completion_stop_resumes_at_its_open_pull_request",
        |sandbox| {
            let fx = Fixture::new(sandbox);
            let host = Host::new(&fx.repo);
            let input = resume_with(&fx, json!({"failed_step_id": "complete_pr"}));
            let resumed = action(&host, "candidate_resume", &input).unwrap();
            assert_eq!(resumed["outcome"], "resumed_carried", "{resumed}");
            assert_eq!(resumed["implement"], false, "{resumed}");
            assert!(resumed["repair"].is_null(), "{resumed}");
            assert_eq!(resumed["reused_branch"], EARLIER, "{resumed}");
            assert_eq!(resumed["reused_head_sha"], fx.earlier_head, "{resumed}");
            assert_eq!(resumed["prior_pull_request"], PRIOR_PR, "{resumed}");
            assert_eq!(
                fs::read_to_string(fx.claim.join("src/feature.txt")).unwrap(),
                "earlier candidate\n",
                "the delivered candidate is applied unchanged"
            );

            // The leaf's `commit` step commits the applied candidate as is.
            git(&fx.claim, &["add", "-A"]);
            git(&fx.claim, &["commit", "-q", "-m", "carried candidate"]);
            let head = git(&fx.claim, &["rev-parse", "HEAD"]);
            let pushed = action(&host, "git_push", &fx.push_input(EARLIER, &resumed)).unwrap();
            assert_eq!(pushed["decision"], "performed_force_with_lease", "{pushed}");
            assert_eq!(fx.remote_tip(EARLIER), head);
            let opened = action(&host, "pr_open", &fx.open_input(EARLIER, &resumed)).unwrap();
            assert_eq!(opened["decision"], "reused", "{opened}");
            assert_eq!(opened["pr_number"], PRIOR_PR, "{opened}");
            assert!(
                !fx.calls().iter().any(|call| call == "pr create"),
                "no second pull request: {:?}",
                fx.calls()
            );
            assert_eq!(fx.open_prs(), vec![PRIOR_PR.to_string()]);
        },
    );
}

/// The same candidate stopped at `validate` still needs its implementer.
fn a_validate_stop_still_runs_the_implementer() {
    isolated(
        "completion::a_validate_stop_still_runs_the_implementer",
        |sandbox| {
            let fx = Fixture::new(sandbox);
            let (outcome, trigger, resumed) = route(&fx, json!({"failed_step_id": "validate"}));
            assert_eq!(outcome, "resumed_repaired", "{resumed}");
            assert_eq!(trigger, "continuation", "{resumed}");
            assert_eq!(resumed["implement"], true, "{resumed}");
            assert_eq!(resumed["reused_branch"], EARLIER, "{resumed}");
        },
    );
}

/// Each stop that asks for a repair keeps its trigger, even at completion.
fn repair_stops_keep_their_implementer_route() {
    isolated(
        "completion::repair_stops_keep_their_implementer_route",
        |sandbox| {
            let rows = [
                (
                    "failure before commit",
                    json!({"failed_step_id": "implement_one"}),
                    "implementation",
                ),
                (
                    "landing stop on a failing check",
                    json!({"failed_step_id": "complete_pr",
                        "landing_stop": "required check `test` failed on the candidate"}),
                    "landing",
                ),
                (
                    "refused before-PR review",
                    json!({"failed_step_id": "review_gate_settle"}),
                    "review",
                ),
                (
                    "interrupted review",
                    json!({"failed_step_id": "complete_pr", "interrupted_review": {
                        "step_id": "re_review", "attempt_id": "attempt-1"}}),
                    "review",
                ),
            ];
            for (case, fields, expected) in rows {
                let fx = Fixture::new(sandbox);
                let (outcome, trigger, resumed) = route(&fx, fields);
                assert_eq!(outcome, "resumed_repaired", "{case}: {resumed}");
                assert_eq!(trigger, expected, "{case}: {resumed}");
                assert_eq!(resumed["implement"], true, "{case}: {resumed}");
            }
        },
    );
}

/// A completion stop whose pull request no longer heads the carried
/// candidate (moved, closed, merged or absent) goes to the implementer.
fn a_pull_request_off_the_carried_head_keeps_the_continuation() {
    isolated(
        "completion::a_pull_request_off_the_carried_head_keeps_the_continuation",
        |sandbox| {
            let at_completion = json!({"failed_step_id": "complete_pr"});
            let moved = Fixture::new(sandbox);
            moved.push_remote_only_commit();
            let closed = Fixture::new(sandbox);
            fs::write(
                closed.forge.join("prs").join(PRIOR_PR).join("state"),
                "CLOSED",
            )
            .unwrap();
            let merged = Fixture::new(sandbox);
            fs::write(
                merged.forge.join("prs").join(PRIOR_PR).join("state"),
                "MERGED",
            )
            .unwrap();
            let absent = Fixture::new(sandbox);
            fs::remove_dir_all(absent.forge.join("prs").join(PRIOR_PR)).unwrap();
            for (case, fx) in [
                ("head differs", &moved),
                ("closed", &closed),
                ("merged", &merged),
                ("absent", &absent),
            ] {
                let (outcome, trigger, resumed) = route(fx, at_completion.clone());
                assert_eq!(outcome, "resumed_repaired", "{case}: {resumed}");
                assert_eq!(trigger, "continuation", "{case}: {resumed}");
                assert_eq!(resumed["implement"], true, "{case}: {resumed}");
            }
        },
    );
}

/// A completion stop that no longer applies onto the moved base is a
/// conflict for the implementer.
fn a_conflicting_completion_stop_is_a_conflict_repair() {
    isolated(
        "completion::a_conflicting_completion_stop_is_a_conflict_repair",
        |sandbox| {
            let fx = Fixture::new(sandbox);
            fs::create_dir_all(fx.repo.join("src")).unwrap();
            fs::write(fx.repo.join("src/feature.txt"), "landed differently\n").unwrap();
            git(&fx.repo, &["add", "src/feature.txt"]);
            git(&fx.repo, &["commit", "-q", "-m", "conflicting base"]);
            let base = git(&fx.repo, &["rev-parse", BASE]);
            git(&fx.claim, &["reset", "-q", "--hard", &base]);
            let host = Host::new(&fx.repo);
            let mut input = resume_with(&fx, json!({"failed_step_id": "complete_pr"}));
            input["base_sha"] = json!(base);
            let resumed = action(&host, "candidate_resume", &input).unwrap();
            assert_eq!(resumed["outcome"], "resumed_repaired", "{resumed}");
            assert_eq!(resumed["repair"]["trigger"], "conflict", "{resumed}");
            assert_eq!(
                resumed["repair"]["conflicting_paths"],
                json!(["src/feature.txt"]),
                "{resumed}"
            );
        },
    );
}

/// Behavior-distinct rows share one bounded family process.
#[test]
fn completion_resume_contracts() {
    isolated("completion::completion_resume_contracts", |_| {
        crate::git_fixture::run_scenarios(&[
            (
                "a_completion_stop_resumes_at_its_open_pull_request",
                a_completion_stop_resumes_at_its_open_pull_request,
            ),
            (
                "a_validate_stop_still_runs_the_implementer",
                a_validate_stop_still_runs_the_implementer,
            ),
            (
                "repair_stops_keep_their_implementer_route",
                repair_stops_keep_their_implementer_route,
            ),
            (
                "a_pull_request_off_the_carried_head_keeps_the_continuation",
                a_pull_request_off_the_carried_head_keeps_the_continuation,
            ),
            (
                "a_conflicting_completion_stop_is_a_conflict_repair",
                a_conflicting_completion_stop_is_a_conflict_repair,
            ),
        ]);
    });
}
