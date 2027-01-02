//! What a completion reads, and how long it sleeps, while it waits on a red
//! base or on pending checks.

use super::*;

const SHARED: &str = "error[E0433]: cannot find module `broken_base`\n";

/// The CI reads each status read was followed by: `runs`, `jobs` and
/// `check-runs`, by status read number.
pub(super) fn ci_reads(fx: &Fixture) -> BTreeMap<usize, Vec<String>> {
    let mut reads = BTreeMap::<usize, Vec<String>>::new();
    for line in fs::read_to_string(fx.forge.join("ci-reads"))
        .unwrap_or_default()
        .lines()
    {
        let (poll, path) = line.split_once(' ').unwrap();
        let kind = path.rsplit('/').next().unwrap().to_string();
        reads.entry(poll.parse().unwrap()).or_default().push(kind);
    }
    reads
}

pub(super) fn full_read(reads: &BTreeMap<usize, Vec<String>>, poll: usize) -> bool {
    reads
        .get(&poll)
        .is_some_and(|kinds| kinds.iter().any(|kind| kind == "runs" || kind == "jobs"))
}

/// A pull request whose required `test` fails exactly as it does on the fork
/// point and on a newer base tip.
fn held_on_red_base(row: &std::path::Path) -> (Rc<Fixture>, Rc<DeliveryHost>, String) {
    held_on_red_checks(row, "failure", &["test"])
}

/// [`held_on_red_base`] with every check in `failed` failing on the head, the
/// fork point and the tip. `script` is the forge's word for that head.
fn held_on_red_checks(
    row: &std::path::Path,
    script: &str,
    failed: &[&str],
) -> (Rc<Fixture>, Rc<DeliveryHost>, String) {
    let jobs = failed
        .iter()
        .map(|name| (*name, "failure"))
        .collect::<Vec<_>>();
    let (fx, host) = opened_review(row);
    fs::write(fx.forge.join("serve-base-checks"), "").unwrap();
    plant_paired_commit_ci(&fx, &fx.candidate, 11, &jobs, SHARED);
    plant_paired_commit_ci(&fx, &fx.local_tip(BASE), 21, &jobs, SHARED);
    let tip = land_on_base(&fx, "still red");
    plant_paired_commit_ci(&fx, &tip, 31, &jobs, SHARED);
    fx.script_checks(&[script]);
    (Rc::new(fx), Rc::new(host), tip)
}

/// Complete with logical time. `on_wait` runs in each sleep, numbered from
/// one; the sleeps are returned in seconds.
pub(super) fn complete_recording_waits(
    host: &DeliveryHost,
    input: &Value,
    on_wait: impl Fn(usize) + 'static,
) -> (Result<Value, String>, Vec<u64>) {
    complete_recording_waits_reading(host, input, 0, on_wait)
}

/// [`complete_recording_waits`] on a clock that moves `read_ms` on every read,
/// as a live completion's clock does between its polls. A reread cap then
/// falls a little later than the poll that set it.
fn complete_recording_waits_reading(
    host: &DeliveryHost,
    input: &Value,
    read_ms: u64,
    on_wait: impl Fn(usize) + 'static,
) -> (Result<Value, String>, Vec<u64>) {
    let waits = Rc::new(std::cell::RefCell::new(Vec::new()));
    let recorded = Rc::clone(&waits);
    let clock = Rc::new(Cell::new(1_000_000_u64));
    let sampled = Rc::clone(&clock);
    let result = orbit_engine::test_support::with_prerequisite_clock(
        move || {
            let now = sampled.get();
            sampled.set(now + read_ms);
            now
        },
        |_, _| {},
        || {
            orbit_engine::test_support::with_vcs_retry_wait(
                move |duration| {
                    let millis = u64::try_from(duration.as_millis()).unwrap();
                    clock.set(clock.get() + millis);
                    recorded.borrow_mut().push(millis / 1000);
                    on_wait(recorded.borrow().len());
                },
                || action(host, "pr_complete", input),
            )
        },
    );
    let waits = waits.borrow().clone();
    (result.map_err(|error| error.to_string()), waits)
}

/// Reading the evidence of a red base costs a run and a job listing for the
/// head, the tip and every commit behind it. While nothing moves, a poll
/// makes one core read and sleeps longer each time. A full read still
/// happens every ten minutes.
#[test]
fn an_unchanged_red_base_costs_one_core_read_per_poll() {
    isolated(
        "auto_fix::red_base_wait::an_unchanged_red_base_costs_one_core_read_per_poll",
        |sandbox| {
            in_fresh_row(sandbox, |row| {
                let (fx, host, tip) = held_on_red_base(row);
                let input = waited_auto_fix_input(&fx, 900, Some(30));
                let (result, waits) = complete_recording_waits(&host, &input, |_| {});
                let error = result.expect_err("a red base admits nothing");
                assert!(error.contains("base_red"), "{error}");
                assert_eq!(
                    waits,
                    [30, 30, 30, 60, 120, 120, 120, 120, 30, 30, 60, 120, 30],
                    "the sleep doubles to 120 s and starts again after a full read"
                );
                let reads = ci_reads(&fx);
                // The first poll proves the hold. The second looks at the
                // base before it reads the evidence once more, and is what
                // the later polls compare with. The ninth is the ten-minute
                // read.
                for poll in 1..=waits.len() {
                    if matches!(poll, 1 | 2 | 9) {
                        assert!(full_read(&reads, poll), "poll {poll}: {reads:?}");
                    } else {
                        assert_eq!(reads[&poll], ["check-runs"], "poll {poll}: {reads:?}");
                    }
                }
                assert!(repair_attempts(&host).is_empty());
                assert_no_merge_or_landing(&fx, &host, TaskStatus::Review, "unchanged");
                assert_eq!(fx.remote_tip(BRANCH), fx.candidate);
                assert_eq!(fx.remote_tip(BASE), tip);
            });
        },
    );
}

#[test]
fn red_base_reread_caps_an_off_boundary_backoff() {
    isolated(
        "auto_fix::red_base_wait::red_base_reread_caps_an_off_boundary_backoff",
        |sandbox| {
            in_fresh_row(sandbox, |row| {
                let (fx, host, _) = held_on_red_base(row);
                let input = waited_auto_fix_input(&fx, 750, Some(110));
                let (result, waits) = complete_recording_waits(&host, &input, |_| {});
                assert!(result.expect_err("base remains red").contains("base_red"));
                assert_eq!(waits, [110, 110, 110, 120, 120, 120, 20, 40]);
                let reads = ci_reads(&fx);
                assert!(full_read(&reads, 1));
                assert!(full_read(&reads, 2));
                for poll in 3..=7 {
                    assert_eq!(reads[&poll], ["check-runs"], "poll {poll}: {reads:?}");
                }
                assert!(full_read(&reads, 8), "{reads:?}");
            });
        },
    );
}

/// The reread falls past a 600-second deadline, and the clock moves while the
/// poll reads. The one sleep reaches the deadline, so the wait expires as a red
/// base rather than failing the next read as an expired budget.
#[test]
fn a_reread_past_the_deadline_expires_as_a_red_base() {
    isolated(
        "auto_fix::red_base_wait::a_reread_past_the_deadline_expires_as_a_red_base",
        |sandbox| {
            in_fresh_row(sandbox, |row| {
                let (fx, host, tip) = held_on_red_base(row);
                let input = waited_auto_fix_input(&fx, 600, Some(600));
                let (result, waits) = complete_recording_waits_reading(&host, &input, 1, |_| {});
                let error = result.expect_err("a red base admits nothing");
                assert!(error.contains("base_red"), "{error}");
                assert_eq!(waits, [600], "the sleep ends on the deadline");
                assert_no_merge_or_landing(&fx, &host, TaskStatus::Review, "unchanged");
                assert_eq!(fx.remote_tip(BRANCH), fx.candidate);
                assert_eq!(fx.remote_tip(BASE), tip);
            });
        },
    );
}

/// On the default poll interval the backoff reaches the reread after the
/// deadline. The clock moves while the poll reads, and the sleeps still sum to
/// the whole budget, so the last wait expires as a red base.
#[test]
fn a_reread_past_the_deadline_expires_as_a_red_base_on_backoff() {
    isolated(
        "auto_fix::red_base_wait::a_reread_past_the_deadline_expires_as_a_red_base_on_backoff",
        |sandbox| {
            in_fresh_row(sandbox, |row| {
                let (fx, host, tip) = held_on_red_base(row);
                let input = waited_auto_fix_input(&fx, 630, Some(30));
                let (result, waits) = complete_recording_waits_reading(&host, &input, 1, |_| {});
                let error = result.expect_err("a red base admits nothing");
                assert!(error.contains("base_red"), "{error}");
                assert_eq!(
                    waits.iter().sum::<u64>(),
                    630,
                    "the waits spend the whole budget: {waits:?}"
                );
                assert_no_merge_or_landing(&fx, &host, TaskStatus::Review, "unchanged");
                assert_eq!(fx.remote_tip(BRANCH), fx.candidate);
                assert_eq!(fx.remote_tip(BASE), tip);
            });
        },
    );
}

/// The poll after a change reads the whole evidence again, and a base refresh
/// rests on what that same poll read. Each change happens during the fourth
/// sleep, so the fifth poll is the first to see it.
#[test]
fn a_change_during_a_red_base_wait_is_read_in_full() {
    auto_fix_table(
        "auto_fix::red_base_wait::a_change_during_a_red_base_wait_is_read_in_full",
        "new_green_tip rerun_passes_on_tip green_tip_jobs_unreadable_once new_red_tip head_moves",
        |case, row| {
            let (fx, host, tip) = held_on_red_base(row);
            // The poll whose full read proves the base green.
            let proven = if case == "green_tip_jobs_unreadable_once" {
                6
            } else {
                5
            };
            if matches!(
                case,
                "new_green_tip" | "rerun_passes_on_tip" | "green_tip_jobs_unreadable_once"
            ) {
                let mut states = vec!["failure"; proven];
                states.push("success");
                fx.script_checks(&states);
            }
            match case {
                "rerun_passes_on_tip" => {
                    stage_commit_jobs(&fx, &tip, 5, Some(&[("test", "success")]));
                }
                "green_tip_jobs_unreadable_once" => {
                    // GitHub shows the tip green while its jobs cannot be
                    // listed. The hold must not settle on that sight.
                    let dir = fx.forge.join("commit-ci").join(&tip);
                    fs::write(
                        dir.join("checks-from-5.json"),
                        serde_json::to_vec(&jobs_listing(31, &[("test", "success")])).unwrap(),
                    )
                    .unwrap();
                    stage_commit_jobs(&fx, &tip, 5, None);
                    stage_commit_jobs(&fx, &tip, 6, Some(&[("test", "success")]));
                }
                _ => {}
            }
            let changing = Rc::clone(&fx);
            let change = case.to_string();
            let input = waited_auto_fix_input(&fx, 300, Some(30));
            let (result, waits) = complete_recording_waits(&host, &input, move |wait| {
                if wait != 4 {
                    return;
                }
                match change.as_str() {
                    "new_green_tip" => {
                        let fixed = land_on_base(&changing, "fix the base");
                        plant_commit_ci(&changing, &fixed, 41, "success", "");
                    }
                    "new_red_tip" => {
                        let red = land_on_base(&changing, "red again");
                        plant_commit_ci(&changing, &red, 41, "failure", SHARED);
                    }
                    "head_moves" => {
                        let moved = changing.git(&[
                            "commit-tree",
                            &format!("{}^{{tree}}", changing.candidate),
                            "-p",
                            &changing.candidate,
                            "-m",
                            "another writer",
                        ]);
                        changing.git(&["push", "origin", &format!("{moved}:refs/heads/{BRANCH}")]);
                    }
                    _ => {}
                }
            });
            assert_eq!(waits[..4], [30, 30, 30, 60], "{case}");
            let reads = ci_reads(&fx);
            for poll in [3, 4] {
                assert_eq!(reads[&poll], ["check-runs"], "{case}: {reads:?}");
            }
            assert!(repair_attempts(&host).is_empty(), "{case}");
            match case {
                "head_moves" => {
                    let error = result.expect_err("an unreviewed head is refused");
                    assert!(!error.contains("base_red"), "{case}: {error}");
                    assert_no_merge_or_landing(&fx, &host, TaskStatus::Review, case);
                }
                "new_red_tip" => {
                    let error = result.expect_err("the base is still red");
                    assert!(error.contains("base_red"), "{case}: {error}");
                    assert!(full_read(&reads, 5), "{case}: {reads:?}");
                    assert_eq!(waits[4], 30, "{case}: a change restarts the sleep");
                    assert_no_merge_or_landing(&fx, &host, TaskStatus::Review, case);
                    assert_eq!(fx.remote_tip(BRANCH), fx.candidate, "{case}");
                }
                _ => {
                    let output = result.unwrap_or_else(|error| panic!("{case}: {error}"));
                    assert!(full_read(&reads, proven), "{case}: {reads:?}");
                    let refreshed = fx.remote_tip(BRANCH);
                    assert_ne!(refreshed, fx.candidate, "{case}: the head is refreshed");
                    assert_eq!(output["merge"]["head_sha"], refreshed, "{case}");
                }
            }
        },
    );
}

/// A base that moves faster than its checks finish always has a running tip.
/// The wait then rests on the newest finished commit behind it: a green one
/// that contains the recorded red commit refreshes the head onto the running
/// tip, and the refreshed head merges only on its own required checks. A newer
/// red one, a newer one that timed out, never started or ended in an unknown
/// way, or a green one older than the recorded red keeps the wait. The last
/// also holds when nothing runs: the recorded red commit's rerun was cancelled
/// and the tip changes documents only.
#[test]
fn a_green_commit_behind_a_running_tip_ends_the_wait() {
    auto_fix_table(
        "auto_fix::red_base_wait::a_green_commit_behind_a_running_tip_ends_the_wait",
        "repaired repaired_behind_cancelled refreshed_head_fails newer_red newer_timed_out \
         newer_startup_failure newer_stale green_before_recorded_red green_before_cancelled_red",
        |case, row| {
            let (fx, host) = opened_review(row);
            fs::write(fx.forge.join("serve-base-checks"), "").unwrap();
            plant_commit_ci(&fx, &fx.candidate, 11, "failure", SHARED);
            plant_commit_ci(&fx, &fx.local_tip(BASE), 21, "failure", SHARED);
            let green_first = case.starts_with("green_before_");
            if green_first {
                let green = land_on_base(&fx, "green for a while");
                plant_commit_ci(&fx, &green, 26, "success", "");
            }
            let red = land_on_base(&fx, "red");
            plant_commit_ci(&fx, &red, 31, "failure", SHARED);
            if green_first {
                // The recorded red commit runs again, or that rerun was
                // cancelled, from the poll that first sees the new tip, so an
                // older green one is the newest finished commit.
                let rerun = match case {
                    "green_before_cancelled_red" => "cancelled",
                    _ => "",
                };
                stage_commit_jobs(&fx, &red, 5, Some(&[("test", rerun)]));
            }
            let refreshes = case.starts_with("repaired") || case == "refreshed_head_fails";
            // Five polls, and the publication's own read of the old head.
            let mut states = vec!["failure"; if refreshes { 6 } else { 5 }];
            match case {
                _ if case.starts_with("repaired") => states.extend(["pending", "success"]),
                "refreshed_head_fails" => states.extend(["pending", "failure"]),
                _ => {}
            }
            fx.script_checks(&states);
            let (fx, host) = (Rc::new(fx), Rc::new(host));
            let (changing, change) = (Rc::clone(&fx), case.to_string());
            let input = waited_auto_fix_input(&fx, 300, Some(30));
            let (result, waits) = complete_recording_waits(&host, &input, move |wait| {
                if wait != 4 {
                    return;
                }
                if change == "green_before_cancelled_red" {
                    land_docs_only_tip(&changing);
                    return;
                }
                if !change.starts_with("green_before_") {
                    let fixed = land_on_base(&changing, "fix the base");
                    plant_commit_ci(&changing, &fixed, 41, "success", "");
                }
                match change.as_str() {
                    "newer_red" => {
                        let red = land_on_base(&changing, "red again");
                        plant_commit_ci(&changing, &red, 51, "failure", SHARED);
                    }
                    "newer_timed_out" | "newer_startup_failure" | "newer_stale" => {
                        let stopped = land_on_base(&changing, "no verdict to trust");
                        let conclusion = change.trim_start_matches("newer_");
                        plant_commit_ci(&changing, &stopped, 51, conclusion, "");
                    }
                    "repaired_behind_cancelled" => {
                        let replaced = land_on_base(&changing, "its queued run was replaced");
                        plant_commit_ci(&changing, &replaced, 51, "cancelled", "");
                    }
                    _ => {}
                }
                let running = land_on_base(&changing, "still running");
                plant_commit_ci(&changing, &running, 61, "", "");
            });
            let tip = fx.remote_tip(BASE);
            assert_eq!(waits[..4], [30, 30, 30, 60], "{case}");
            let head = fx.remote_tip(BRANCH);
            if refreshes {
                let parents = git(&fx.repo, &["rev-list", "--parents", "-n", "1", &head]);
                assert_eq!(
                    parents.split_whitespace().collect::<Vec<_>>(),
                    [head.as_str(), fx.candidate.as_str(), tip.as_str()],
                    "{case}: one clean merge of the running tip: {result:?}"
                );
            } else {
                assert_eq!(head, fx.candidate, "{case}: the head is not refreshed");
            }
            if case.starts_with("repaired") {
                let output = result.unwrap_or_else(|error| panic!("{case}: {error}"));
                assert_eq!(output["merge"]["head_sha"], head, "{case}");
                assert!(
                    waits.len() > 4,
                    "{case}: the merge waited for the new head's pending checks: {waits:?}"
                );
                assert!(repair_attempts(&host).is_empty(), "{case}");
                return;
            }
            let error = result.expect_err("nothing may merge");
            assert_no_merge_or_landing(&fx, &host, TaskStatus::Review, case);
            if case != "refreshed_head_fails" {
                assert!(error.contains("base_red"), "{case}: {error}");
                assert!(repair_attempts(&host).is_empty(), "{case}");
            }
        },
    );
}

/// Completion's pending wait sleeps longer while no check changes, as landing
/// does, and ends on the first poll that sees them pass. This holds as well
/// when no operator can be offered the merge: on a watch without merge
/// authority, and on a completion that names only its batch.
#[test]
fn unchanged_pending_checks_back_off_in_completion() {
    auto_fix_table(
        "auto_fix::red_base_wait::unchanged_pending_checks_back_off_in_completion",
        "merging watching batch_only",
        |case, row| {
            let (fx, host) = opened_review(row);
            fx.script_checks(&[
                "pending", "pending", "pending", "pending", "pending", "success",
            ]);
            let mut input = match case {
                "watching" => auto_fix_input(&fx),
                "batch_only" => fx.complete_ungated_input(),
                _ => fx.complete_input(),
            };
            if case == "batch_only" {
                let input = input.as_object_mut().unwrap();
                let run = input.remove("run_id");
                let run = input.remove("job_run_id").or(run).unwrap();
                input.insert("batch_id".to_string(), run);
            }
            input["max_wait_seconds"] = json!(900);
            input["poll_interval_seconds"] = json!(30);
            let (result, waits) = complete_recording_waits(&host, &input, |_| {});
            let output = result.unwrap_or_else(|error| panic!("{case}: {error}"));
            assert_eq!(waits, [30, 30, 60, 120, 120], "{case}");
            if case == "watching" {
                assert_eq!(output["merge"]["reason"], "auto_fix_mergeable", "{case}");
                assert_no_merge_or_landing(&fx, &host, TaskStatus::Review, case);
            } else {
                assert_eq!(output["merge"]["merged"], true, "{case}");
                assert_eq!(host.status(TASK_ID), TaskStatus::Done, "{case}");
            }
        },
    );
}

fn check_runs_queries(fx: &Fixture) -> BTreeMap<usize, Vec<String>> {
    let mut queries = BTreeMap::<usize, Vec<String>>::new();
    for line in fs::read_to_string(fx.forge.join("check-runs-queries"))
        .unwrap_or_default()
        .lines()
    {
        let (poll, endpoint) = line.split_once(' ').unwrap();
        queries
            .entry(poll.parse().unwrap())
            .or_default()
            .push(endpoint.to_string());
    }
    queries
}

/// Write a check listing whose first page holds 100 unrelated passing checks.
/// The `(name, conclusion)` checks follow, on page 2 of an unfiltered read.
fn write_multipage_checks(fx: &Fixture, sha: &str, file_name: &str, checks: &[(&str, &str)]) {
    let mut jobs = Vec::with_capacity(100 + checks.len());
    for idx in 0..100 {
        jobs.push(json!({
            "id": 1000 + idx,
            "name": format!("other-{idx:03}"),
            "status": "completed",
            "conclusion": "success",
        }));
    }
    for (idx, (name, conclusion)) in checks.iter().enumerate() {
        jobs.push(json!({
            "id": 31 + idx,
            "name": name,
            "status": "completed",
            "conclusion": conclusion,
        }));
    }
    let dir = fx.forge.join("commit-ci").join(sha);
    fs::write(
        dir.join(file_name),
        serde_json::to_vec(&json!({ "total_count": jobs.len(), "jobs": jobs })).unwrap(),
    )
    .unwrap();
}

/// A base commit with 101 check runs (and `test` on page 2 if unfiltered)
/// still costs one core read per unchanged hold poll because the sight filters
/// by `check_name` and refuses to paginate past page 1.
#[test]
fn multi_page_base_checks_keep_one_core_read_per_poll() {
    isolated(
        "auto_fix::red_base_wait::multi_page_base_checks_keep_one_core_read_per_poll",
        |sandbox| {
            in_fresh_row(sandbox, |row| {
                let (fx, host, tip) = held_on_red_base(row);
                write_multipage_checks(&fx, &tip, "checks-from-1.json", &[("test", "failure")]);
                let input = waited_auto_fix_input(&fx, 900, Some(30));
                let (result, waits) = complete_recording_waits(&host, &input, |_| {});
                let error = result.expect_err("a red base admits nothing");
                assert!(error.contains("base_red"), "{error}");
                assert_eq!(
                    waits,
                    [30, 30, 30, 60, 120, 120, 120, 120, 30, 30, 60, 120, 30],
                    "backoff matches the single-page hold"
                );
                let reads = ci_reads(&fx);
                let queries = check_runs_queries(&fx);
                for poll in 1..=waits.len() {
                    if matches!(poll, 1 | 2 | 9) {
                        assert!(full_read(&reads, poll), "poll {poll}: {reads:?}");
                    } else {
                        assert_eq!(reads[&poll], ["check-runs"], "poll {poll}: {reads:?}");
                        let poll_queries = &queries[&poll];
                        assert_eq!(poll_queries.len(), 1, "poll {poll}: {poll_queries:?}");
                        assert!(
                            poll_queries[0].contains("check_name=test"),
                            "poll {poll}: {poll_queries:?}"
                        );
                        assert!(
                            !poll_queries[0].contains("page=2"),
                            "poll {poll}: {poll_queries:?}"
                        );
                    }
                }
                assert!(
                    queries
                        .values()
                        .flatten()
                        .all(|endpoint| !endpoint.contains("page=2")),
                    "no page 2 requested: {queries:?}"
                );
                assert_no_merge_or_landing(&fx, &host, TaskStatus::Review, "unchanged");
                assert_eq!(fx.remote_tip(BRANCH), fx.candidate);
                assert_eq!(fx.remote_tip(BASE), tip);
            });
        },
    );
}

/// One name filter cannot cover two failed checks, so a hold on both reads
/// every page of a long listing. It still waits without the full evidence.
#[test]
fn several_failed_checks_read_every_base_page_and_keep_the_cheap_wait() {
    isolated(
        "auto_fix::red_base_wait::several_failed_checks_read_every_base_page_and_keep_the_cheap_wait",
        |sandbox| {
            in_fresh_row(sandbox, |row| {
                let (fx, host, tip) = held_on_red_checks(row, "paired_failure", &["test", "lint"]);
                let failed = [("test", "failure"), ("lint", "failure")];
                write_multipage_checks(&fx, &tip, "checks-from-1.json", &failed);
                let input = waited_auto_fix_input(&fx, 300, Some(30));
                let (result, waits) = complete_recording_waits(&host, &input, |_| {});
                let error = result.expect_err("a red base admits nothing");
                assert!(error.contains("base_red"), "{error}");
                let reads = ci_reads(&fx);
                let queries = check_runs_queries(&fx);
                assert!(waits.len() > 3, "{waits:?}");
                for poll in 3..=waits.len() {
                    assert_eq!(
                        reads[&poll],
                        ["check-runs", "check-runs"],
                        "poll {poll}: {reads:?}"
                    );
                    assert!(
                        queries[&poll][1].ends_with("&page=2"),
                        "poll {poll}: {queries:?}"
                    );
                }
                assert_no_merge_or_landing(&fx, &host, TaskStatus::Review, "unchanged");
            });
        },
    );
}

/// When `test` sits on page 2 of a 101-check base commit and turns green during
/// a hold, the next single-page `check_name=test` probe sees it pass and runs
/// fresh full evidence before refreshing the base and landing.
#[test]
fn green_check_on_base_page_two_is_read_in_full_and_refreshes() {
    isolated(
        "auto_fix::red_base_wait::green_check_on_base_page_two_is_read_in_full_and_refreshes",
        |sandbox| {
            in_fresh_row(sandbox, |row| {
                let (fx, host, tip) = held_on_red_base(row);
                write_multipage_checks(&fx, &tip, "checks-from-1.json", &[("test", "failure")]);
                write_multipage_checks(&fx, &tip, "checks-from-5.json", &[("test", "success")]);
                stage_commit_jobs(&fx, &tip, 5, Some(&[("test", "success")]));
                fx.script_checks(&[
                    "failure", "failure", "failure", "failure", "failure", "success",
                ]);
                let input = waited_auto_fix_input(&fx, 300, Some(30));
                let (result, waits) = complete_recording_waits(&host, &input, |_| {});
                let output = result.unwrap_or_else(|error| panic!("{error}"));
                assert_eq!(waits[..4], [30, 30, 30, 60]);
                let reads = ci_reads(&fx);
                let queries = check_runs_queries(&fx);
                for poll in [3, 4] {
                    assert_eq!(reads[&poll], ["check-runs"], "poll {poll}: {reads:?}");
                    assert_eq!(queries[&poll].len(), 1, "poll {poll}: {queries:?}");
                    assert!(
                        queries[&poll][0].contains("check_name=test"),
                        "poll {poll}: {queries:?}"
                    );
                }
                assert!(full_read(&reads, 5), "{reads:?}");
                assert!(
                    queries
                        .values()
                        .flatten()
                        .all(|endpoint| !endpoint.contains("page=2")),
                    "no page 2 requested: {queries:?}"
                );
                let refreshed = fx.remote_tip(BRANCH);
                assert_ne!(refreshed, fx.candidate, "the head is refreshed");
                assert_eq!(output["merge"]["head_sha"], refreshed);
            });
        },
    );
}

/// When `pr view` omits `statusCheckRollup` and GraphQL's rollup query fails
/// (forcing `rest_rollup` on full status reads), steady hold polls skip the
/// REST head rollup and still cost one core read on the base tip.
#[test]
fn rest_rollup_fallback_keeps_one_core_read_during_steady_hold() {
    isolated(
        "auto_fix::red_base_wait::rest_rollup_fallback_keeps_one_core_read_during_steady_hold",
        |sandbox| {
            in_fresh_row(sandbox, |row| {
                let (fx, host, tip) = held_on_red_base(row);
                fs::write(fx.forge.join("omit-rollup"), "").unwrap();
                fs::write(fx.forge.join("rollup-graphql-fault"), "").unwrap();
                let input = waited_auto_fix_input(&fx, 900, Some(30));
                let (result, waits) = complete_recording_waits(&host, &input, |_| {});
                let error = result.expect_err("a red base admits nothing");
                assert!(error.contains("base_red"), "{error}");
                assert_eq!(
                    waits,
                    [30, 30, 30, 60, 120, 120, 120, 120, 30, 30, 60, 120, 30],
                    "backoff continues while GraphQL defers the head rollup"
                );
                let reads = ci_reads(&fx);
                let queries = check_runs_queries(&fx);
                for poll in 1..=waits.len() {
                    if matches!(poll, 1 | 2 | 9) {
                        assert!(full_read(&reads, poll), "poll {poll}: {reads:?}");
                        assert!(
                            reads[&poll].iter().any(|kind| kind == "status"),
                            "poll {poll} ran full rest_rollup: {reads:?}"
                        );
                    } else {
                        assert_eq!(reads[&poll], ["check-runs"], "poll {poll}: {reads:?}");
                        assert_eq!(queries[&poll].len(), 1, "poll {poll}: {queries:?}");
                        assert!(
                            queries[&poll][0].contains(&format!("/commits/{tip}/check-runs")),
                            "poll {poll} checked only the base tip: {:?}",
                            queries[&poll]
                        );
                    }
                }
                assert!(repair_attempts(&host).is_empty());
                assert_no_merge_or_landing(&fx, &host, TaskStatus::Review, "unchanged");
                assert_eq!(fx.remote_tip(BRANCH), fx.candidate);
                assert_eq!(fx.remote_tip(BASE), tip);
            });
        },
    );
}

/// With GraphQL rollup faults active throughout the wait, a green base tip
/// breaks out of the hold and runs a fresh full status read (including
/// `rest_rollup`) and CI evidence read before refreshing the base and landing.
#[test]
fn rest_rollup_fallback_reads_fresh_full_evidence_before_refresh() {
    isolated(
        "auto_fix::red_base_wait::rest_rollup_fallback_reads_fresh_full_evidence_before_refresh",
        |sandbox| {
            in_fresh_row(sandbox, |row| {
                let (fx, host, _tip) = held_on_red_base(row);
                fs::write(fx.forge.join("omit-rollup"), "").unwrap();
                fs::write(fx.forge.join("rollup-graphql-fault"), "").unwrap();
                fx.script_checks(&[
                    "failure", "failure", "failure", "failure", "failure", "failure", "success",
                ]);
                let changing = Rc::clone(&fx);
                let input = waited_auto_fix_input(&fx, 300, Some(30));
                let (result, waits) = complete_recording_waits(&host, &input, move |wait| {
                    if wait == 4 {
                        let fixed = land_on_base(&changing, "fix the base");
                        plant_commit_ci(&changing, &fixed, 41, "success", "");
                    }
                });
                let output = result.unwrap_or_else(|error| panic!("{error}"));
                assert_eq!(waits[..4], [30, 30, 30, 60]);
                let reads = ci_reads(&fx);
                for poll in [3, 4] {
                    assert_eq!(reads[&poll], ["check-runs"], "poll {poll}: {reads:?}");
                }
                // Poll 5's hold probe sees the new base tip (reads=5) and defers
                // to a fresh full PR status + CI evidence read (reads=6).
                assert!(full_read(&reads, 6), "{reads:?}");
                assert!(
                    reads[&6].iter().any(|kind| kind == "status"),
                    "recovery ran full rest_rollup: {reads:?}"
                );
                let refreshed = fx.remote_tip(BRANCH);
                assert_ne!(refreshed, fx.candidate, "the head is refreshed");
                assert_eq!(output["merge"]["head_sha"], refreshed);
            });
        },
    );
}

/// The order several pull requests met at once: the base still passed the
/// check, then failed it with the head's own diagnostic, and the recorded hold
/// was followed by a repair. The fork point passed the check, so once the red
/// tip's result goes away (its job runs again, or a newer tip is still
/// running) only an older green commit is left to read, and that one says
/// nothing about the recorded failure. The hold stands until a base commit
/// that contains the red one passes the check, which refreshes the head, or
/// until the head itself fails differently, which is the candidate's.
#[test]
fn a_recorded_red_base_admits_no_repair_until_the_base_passes() {
    auto_fix_table(
        "auto_fix::red_base_wait::a_recorded_red_base_admits_no_repair_until_the_base_passes",
        "tip_reruns tip_unreadable newer_tip_running tip_fails_differently base_fixed \
         head_fails_differently",
        |case, row| {
            let (fx, host) = opened_review(row);
            let fork_point = fx.local_tip(BASE);
            plant_commit_ci(&fx, &fork_point, 21, "success", "");
            let tip = land_on_base(&fx, "its dependency is about to break");
            plant_commit_ci(&fx, &tip, 31, "failure", SHARED);
            plant_commit_ci(&fx, &fx.candidate, 11, "failure", SHARED);
            // Green on the first read, red with the head's diagnostic from
            // the second.
            stage_commit_jobs(&fx, &tip, 1, Some(&[("test", "success")]));
            stage_commit_jobs(&fx, &tip, 2, Some(&[("test", "failure")]));
            match case {
                "tip_reruns" => stage_commit_jobs(&fx, &tip, 4, Some(&[("test", "")])),
                "tip_unreadable" => stage_commit_jobs(&fx, &tip, 4, None),
                "tip_fails_differently" => fs::write(
                    fx.forge.join("commit-ci").join(&tip).join("log-from-4"),
                    "error[E0599]: no method named `reran_base`\n",
                )
                .unwrap(),
                "head_fails_differently" => {
                    stage_commit_jobs(&fx, &tip, 4, Some(&[("test", "")]));
                    fs::write(
                        fx.forge
                            .join("commit-ci")
                            .join(&fx.candidate)
                            .join("log-from-4"),
                        "error[E0599]: no method named `reran_head`\n",
                    )
                    .unwrap();
                }
                _ => {}
            }
            let mut states = vec!["pending"];
            states.extend(["failure"; 3]);
            if case == "base_fixed" {
                states.push("success");
            }
            fx.script_checks(&states);
            let (fx, host) = (Rc::new(fx), Rc::new(host));
            let (changing, change) = (Rc::clone(&fx), case.to_string());
            let input = waited_auto_fix_input(&fx, 60, Some(5));
            let (result, _) = complete_recording_waits(&host, &input, move |wait| {
                if wait != 3 {
                    return;
                }
                match change.as_str() {
                    "newer_tip_running" => {
                        let running = land_on_base(&changing, "still running");
                        plant_commit_ci(&changing, &running, 41, "", "");
                    }
                    "base_fixed" => {
                        let fixed = land_on_base(&changing, "fix the base");
                        plant_commit_ci(&changing, &fixed, 41, "success", "");
                    }
                    _ => {}
                }
            });
            let attempts = repair_attempts(&host);
            let recorded = host
                .history(TASK_ID)
                .iter()
                .filter_map(PrAutoFixBaseRed::from_entry)
                .any(|record| {
                    record.failed_head == fx.candidate && record.red_commits() == [tip.as_str()]
                });
            assert!(recorded, "{case}: the red base is recorded: {result:?}");
            if case == "head_fails_differently" {
                let error = result.expect_err("the candidate needs a repair");
                assert!(is_check_repair(&error), "{case}: {error}");
                assert_eq!(attempts.len(), 1, "{case}");
                return;
            }
            assert!(attempts.is_empty(), "{case}: {attempts:?} {result:?}");
            if case == "base_fixed" {
                let output = result.unwrap_or_else(|error| panic!("{case}: {error}"));
                let refreshed = fx.remote_tip(BRANCH);
                assert_ne!(refreshed, fx.candidate, "{case}: the head is refreshed");
                assert_eq!(output["merge"]["head_sha"], refreshed, "{case}");
                return;
            }
            let error = result.expect_err("the base is still red");
            assert!(error.contains("base_red"), "{case}: {error}");
            assert_no_merge_or_landing(&fx, &host, TaskStatus::Review, case);
            assert_eq!(fx.remote_tip(BRANCH), fx.candidate, "{case}");
        },
    );
}
