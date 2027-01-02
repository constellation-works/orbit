//! One repair for pull requests that fail a required check the same way.

use orbit_engine::RunLifecycle;
use orbit_types::workflow::{
    JobRunState, PR_AUTO_FIX_HEAD_FAILURE_EVENT, PR_AUTO_FIX_SHARED_REPAIR_EVENT,
    PrAutoFixFailedCheck, PrAutoFixLeadState, PrAutoFixLeadingRepair, PrAutoFixSharedRepair,
    PrAutoFixSharedRepairHold, decide_shared_repair, pr_auto_fix_leads,
};

use super::red_base_wait::{ci_reads, complete_recording_waits, full_read};
use super::*;

const LEAD_TASK: &str = "T-lead";

const LEAD_RUN: &str = "jrun-lead";

const LEAD_PR: &str = "41";

/// Breaks on the day it is published, whatever the base last ran.
const ADVISORY: &str = "error[unsound]: potential undefined behavior in a dependency\n";

/// The shared-repair answer the owning host gives, over the fixture's tasks.
pub(in crate::pr_landing) fn decide_shared(
    host: &DeliveryHost,
    request: &orbit_engine::PrAutoFixRequest,
) -> Option<PrAutoFixSharedRepair> {
    let leads = host
        .tasks
        .lock()
        .unwrap()
        .keys()
        .filter(|id| !request.task_ids.contains(id))
        .cloned()
        .collect::<Vec<_>>()
        .iter()
        .flat_map(|id| pr_auto_fix_leads(id, &host.history(id)))
        .collect::<Vec<_>>();
    decide_shared_repair(
        request.failure.as_ref()?,
        TASK_ID,
        &host.history(TASK_ID),
        &leads,
        request.landed_repair_applied,
        &|repair| {
            PrAutoFixLeadState::of(
                Some(host.status(&repair.task_id)),
                RunLifecycle::get_job_run(host, &repair.run_id)
                    .unwrap()
                    .map(|run| run.state),
            )
        },
    )
}

/// Pull request 41's admitted repair of `signature`, still running.
fn seed_leader(host: &DeliveryHost, signature: &str, base: &str, outside_candidate: bool) {
    let mut lead = host.task(TASK_ID);
    lead.id = LEAD_TASK.into();
    host.tasks.lock().unwrap().insert(LEAD_TASK.into(), lead);
    host.record_run_state(LEAD_RUN, JobRunState::Running);
    let failure = PrAutoFixHeadFailure {
        pr_number: LEAD_PR.into(),
        failed_head: "4".repeat(40),
        base_branch: Some(base.into()),
        run_id: LEAD_RUN.into(),
        checks: vec![PrAutoFixFailedCheck {
            check: "CI / test".into(),
            step: "Run tests".into(),
            signature: signature.into(),
        }],
        outside_candidate,
    };
    host.history.lock().unwrap().insert(
        LEAD_TASK.into(),
        vec![
            TaskHistoryEntry::new(Utc::now(), "system", PR_AUTO_FIX_HEAD_FAILURE_EVENT)
                .with_note(Some(failure.history_note()))
                .with_decision(Some(TaskDecision::PrAutoFixHeadFailure(failure))),
        ],
    );
}

/// A pull request whose required check fails with `log` while the base, at the
/// fork point and now, last passed it.
fn failing_on_a_green_base(
    row: &std::path::Path,
    log: impl Fn(&Fixture) -> String,
) -> (Rc<Fixture>, Rc<DeliveryHost>) {
    let (fx, host) = opened_review(row);
    fs::write(fx.forge.join("serve-base-checks"), "").unwrap();
    plant_commit_ci(&fx, &fx.local_tip(BASE), 21, "success", "");
    plant_commit_ci(&fx, &fx.candidate, 11, "failure", &log(&fx));
    fx.script_checks(&["failure"]);
    (Rc::new(fx), Rc::new(host))
}

fn holds(host: &DeliveryHost) -> Vec<PrAutoFixSharedRepairHold> {
    host.history(TASK_ID)
        .iter()
        .filter(|entry| entry.event == PR_AUTO_FIX_SHARED_REPAIR_EVENT)
        .map(|entry| PrAutoFixSharedRepairHold::from_entry(entry).expect("a typed hold"))
        .collect()
}

fn signature() -> String {
    ADVISORY.trim().to_string()
}

/// The second pull request to fail with a diagnostic waits for the first
/// one's repair. What ends the wait decides what follows: a landed repair
/// refreshes the head, an ended one leaves the failure to this pull request.
#[test]
fn a_shared_diagnostic_waits_for_the_pull_request_already_repairing_it() {
    auto_fix_table(
        "auto_fix::shared_repair::a_shared_diagnostic_waits_for_the_pull_request_already_repairing_it",
        "still_repairing lands ends",
        |case, row| {
            let (fx, host) = failing_on_a_green_base(row, |_| ADVISORY.into());
            seed_leader(&host, &signature(), BASE, true);
            if case == "lands" {
                fx.script_checks(&["failure", "failure", "failure", "failure", "success"]);
            }
            let input = waited_auto_fix_input(&fx, 60, Some(5));
            let (changing, leading, change) = (Rc::clone(&fx), Rc::clone(&host), case.to_string());
            let (result, _) = complete_recording_waits(&host, &input, move |wait| {
                if wait != 3 {
                    return;
                }
                assert_eq!(holds(&leading).len(), 1, "{change}: held before it changes");
                match change.as_str() {
                    "lands" => {
                        let fixed = land_on_base(&changing, "upgrade the dependency");
                        plant_commit_ci(&changing, &fixed, 41, "success", "");
                        leading
                            .tasks
                            .lock()
                            .unwrap()
                            .get_mut(LEAD_TASK)
                            .unwrap()
                            .status = TaskStatus::Done;
                    }
                    "ends" => leading.record_run_state(LEAD_RUN, JobRunState::Failed),
                    _ => {}
                }
            });
            let recorded = holds(&host);
            assert_eq!(recorded.len(), 1, "{case}: {recorded:?} {result:?}");
            assert_eq!(recorded[0].failed_head, fx.candidate, "{case}");
            assert_eq!(
                recorded[0].leader,
                PrAutoFixLeadingRepair {
                    task_id: LEAD_TASK.into(),
                    pr_number: LEAD_PR.into(),
                    head_sha: "4".repeat(40),
                    run_id: LEAD_RUN.into(),
                },
                "{case}"
            );
            let attempts = repair_attempts(&host);
            match case {
                "still_repairing" => {
                    let error = result.expect_err("the wait runs out");
                    assert!(attempts.is_empty(), "{attempts:?}");
                    assert!(error.contains("pull request #41"), "{error}");
                    // The green base does not end this wait, so it stays cheap:
                    // only the poll that found the leader and the one that
                    // first looked read in full.
                    let reads = ci_reads(&fx);
                    let full = reads.keys().filter(|poll| full_read(&reads, **poll));
                    assert!(full.count() <= 2, "{reads:?}");
                    let error = super::complete_with_logical_clock(&host, &input)
                        .expect_err("a later completion waits for the same repair");
                    assert_refusal(&error, DeliveryRefusal::BaseChecksPending, case);
                    assert_eq!(holds(&host).len(), 1, "one standing hold, one record");
                    assert_eq!(fx.remote_tip(BRANCH), fx.candidate);
                    assert_no_merge_or_landing(&fx, &host, TaskStatus::Review, case);
                }
                "lands" => {
                    let output = result.unwrap_or_else(|error| panic!("{error}"));
                    assert!(attempts.is_empty(), "{attempts:?}");
                    let refreshed = fx.remote_tip(BRANCH);
                    assert_ne!(refreshed, fx.candidate);
                    assert_eq!(output["merge"]["head_sha"], refreshed);
                    fx.git(&["merge-base", "--is-ancestor", BASE, &refreshed]);
                }
                _ => {
                    let error = result.expect_err("the failure is this pull request's now");
                    assert!(is_check_repair(&error), "{error}");
                    assert_eq!(attempts.len(), 1, "{attempts:?}");
                }
            }
        },
    );
}

/// Only the same diagnostic, on the same base, outside both candidates and
/// still being repaired, is shared. Anything else keeps its own repair, and a
/// failure that names no diagnostic keeps the hold it had.
#[test]
fn a_failure_no_other_repair_covers_is_repaired_as_before() {
    auto_fix_table(
        "auto_fix::shared_repair::a_failure_no_other_repair_covers_is_repaired_as_before",
        "cites_changed_file leader_changed_the_file other_diagnostic other_base leader_ended \
         no_diagnostic",
        |case, row| {
            let (fx, host) = failing_on_a_green_base(row, |fx| match case {
                "cites_changed_file" => {
                    let changed = fx.git(&["diff", "--name-only", BASE, &fx.candidate]);
                    format!("{ADVISORY}  --> {}:1:1\n", changed.lines().next().unwrap())
                }
                "no_diagnostic" => "##[error]Process completed with exit code 1.\n".into(),
                _ => ADVISORY.into(),
            });
            let (signature, base, outside) = match case {
                "other_diagnostic" => ("error[yanked]: a crate was yanked".into(), BASE, true),
                "other_base" => (signature(), "release", true),
                "leader_changed_the_file" => (signature(), BASE, false),
                _ => (signature(), BASE, true),
            };
            seed_leader(&host, &signature, base, outside);
            if case == "leader_ended" {
                host.record_run_state(LEAD_RUN, JobRunState::Success);
            }
            let input = waited_auto_fix_input(&fx, 30, Some(5));
            let (result, _) = complete_recording_waits(&host, &input, |_| {});
            let error = result.expect_err("the head still fails");
            assert!(holds(&host).is_empty(), "{case}: {error}");
            let attempts = repair_attempts(&host).len();
            if case == "no_diagnostic" {
                assert_eq!(attempts, 0, "{case}: {error}");
                assert!(error.contains("names no emitted diagnostic"), "{error}");
                return;
            }
            assert!(is_check_repair(&error), "{case}: {error}");
            assert_eq!(attempts, 1, "{case}");
        },
    );
}
