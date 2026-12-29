//! A held delivery merged by hand closes on an accepted security review of
//! exactly the merged head, and stays open in every other case.

use orbit_core::app::task;
use orbit_types::desktop::DesktopReviewDecision::{Accept, ChangesRequested};
use orbit_types::task::TaskHistoryEntry;
use orbit_types::telemetry::AuditEventStatus;
use orbit_types::workflow::PR_COMPLETION_MUTATION_STARTED_EVENT;
use serde_json::{Value, json};

use super::awaiting_approval::{AUTHOR, Delivery, REVIEWER, provider, request_review};
use super::close_refusal::{LANDS_ON_BASE, merge_outside_at};
use super::session_link::delivery_commits;
use super::settlement_refusal::{
    record_completion_hold, record_open_decision, record_unmet_hold_event, refusal_entries,
    unmet_criterion_report,
};
use super::*;

crate::scenario_table!(
    reviewed_merge,
    a_security_review_of_the_merged_head_closes_a_held_delivery,
    a_held_delivery_stays_open_without_that_review,
    an_unmet_criterion_or_an_open_decision_holds_a_reviewed_delivery,
    a_merge_orbit_sent_is_not_a_merge_by_hand,
    a_security_review_under_a_stopped_claim_closes_a_follower_delivery,
    an_execution_claim_refuses_every_other_review
);

const OTHER_HEAD: &str = "1111111111111111111111111111111111111111";

const RULE: &str = "[[completion.hold]]\nname = \"owner sign-off\"\npaths = [\"guarded.txt\"]\n";

/// A delivery under a recorded completion hold.
fn held() -> Delivery {
    let delivery = Delivery::new("");
    record_completion_hold(&delivery.fx, &delivery.task);
    delivery
}

fn security_review(delivery: &Delivery, head: &str, session: &str) {
    delivery
        .review(Accept, head, session, true)
        .expect("the verdict is accepted");
}

/// Someone merges the delivery's pull request on GitHub.
fn merged_by_hand(delivery: &Delivery) {
    let fx = &delivery.fx;
    fx.merge(LAND_PR, &delivery.task, BOT, &fx.base.clone());
}

fn assert_closes(delivery: &Delivery, head: &str, case: &str) {
    let fx = &delivery.fx;
    let settled = fx.settle_all();
    let refused = refusal_entries(fx, &delivery.task);
    assert_eq!(settled.len(), 1, "{case}: {refused:?}");
    assert_eq!(fx.status(&delivery.task), TaskStatus::Done, "{case}");
    let close = format!(
        "claude passed a security review of head {head}; merged on GitHub, person not known"
    );
    let history = task::get_task_history(fx.runtime.stored(), &delivery.task).unwrap();
    assert!(
        history.iter().any(|entry| entry
            .note
            .as_deref()
            .is_some_and(|note| note.contains(&close))),
        "{case}: {history:?}"
    );
}

fn assert_stays_open(delivery: &Delivery, why: &str, case: &str) {
    let fx = &delivery.fx;
    assert!(fx.settle_all().is_empty(), "{case}");
    assert_eq!(fx.status(&delivery.task), TaskStatus::Review, "{case}");
    let refused = refusal_entries(fx, &delivery.task);
    assert_eq!(refused.len(), 1, "{case}: {refused:?}");
    assert!(refused[0].reason.contains(why), "{case}: {refused:?}");
}

fn a_security_review_of_the_merged_head_closes_a_held_delivery() {
    {
        let recorded = held();
        security_review(&recorded, LAND_HEAD, REVIEWER);
        merged_by_hand(&recorded);
        assert_closes(&recorded, LAND_HEAD, "a recorded completion hold");
    }
    {
        let ruled = Delivery::new(RULE);
        let (head, merge_commit) = delivery_commits(&ruled.fx);
        ruled.head(&head);
        security_review(&ruled, &head, REVIEWER);
        merged_by_hand(&ruled);
        {
            let mut forge = ruled.fx.forge.0.lock().unwrap();
            let merged = forge.recent.last_mut().unwrap();
            merged.head_sha = head.clone();
            merged.merge_commit = merge_commit;
        }
        assert_closes(&ruled, &head, "a completion.hold rule");
    }
}

fn a_held_delivery_stays_open_without_that_review() {
    let none = "no independent security review covers the merged head";
    {
        let unreviewed = held();
        merged_by_hand(&unreviewed);
        assert_stays_open(&unreviewed, none, "no review");
    }
    {
        let commented = held();
        task::update_task_as_human(
            &commented.fx.runtime,
            &commented.task,
            task::TaskUpdateParams {
                comment: Some("Security review passed at this head.".into()),
                ..Default::default()
            },
            "claude".into(),
        )
        .unwrap();
        merged_by_hand(&commented);
        assert_stays_open(&commented, none, "a comment");
    }
    {
        let plain = held();
        plain.accept(LAND_HEAD, REVIEWER);
        merged_by_hand(&plain);
        let why = "is not a security review";
        assert_stays_open(&plain, why, "a review that was no security review");
    }
    {
        let moved = held();
        moved.head(OTHER_HEAD);
        security_review(&moved, OTHER_HEAD, REVIEWER);
        moved.head(LAND_HEAD);
        merged_by_hand(&moved);
        let why = format!("covers head {OTHER_HEAD}, not the merged head");
        assert_stays_open(&moved, &why, "a review of another head");
    }
    {
        let own = held();
        security_review(&own, LAND_HEAD, AUTHOR);
        merged_by_hand(&own);
        assert_stays_open(&own, "apart from the author", "the author's review");
    }
    {
        let withdrawn = held();
        security_review(&withdrawn, LAND_HEAD, REVIEWER);
        withdrawn
            .review(ChangesRequested, LAND_HEAD, "second-reviewer", true)
            .unwrap();
        merged_by_hand(&withdrawn);
        assert_stays_open(
            &withdrawn,
            "asks for changes",
            "a later request for changes",
        );
    }
    {
        let late = held();
        merged_by_hand(&late);
        security_review(&late, LAND_HEAD, REVIEWER);
        assert_stays_open(
            &late,
            "recorded after the merge",
            "a review after the merge",
        );
    }
}

fn an_unmet_criterion_or_an_open_decision_holds_a_reviewed_delivery() {
    {
        let asked = held();
        security_review(&asked, LAND_HEAD, REVIEWER);
        record_open_decision(&asked.fx, &asked.task);
        merged_by_hand(&asked);
        assert_stays_open(&asked, "an operator decision is still open", "decision");
    }
    {
        let unmet = held();
        security_review(&unmet, LAND_HEAD, REVIEWER);
        unmet.fx.report_unmet_criteria(
            &unmet.task,
            &unmet_criterion_report(1, "missing CLI flag").to_string(),
        );
        record_unmet_hold_event(&unmet.fx, &unmet.task, "held for review: criterion 1 unmet");
        merged_by_hand(&unmet);
        assert_stays_open(&unmet, "criterion 1 unmet", "unmet criterion");
    }
}

/// The audit row a merge request of Orbit's leaves for one phase.
fn merge_row(delivery: &Delivery, phase: &str, detail: Value) {
    let runtime = &delivery.fx.runtime;
    orbit_core::app::audit::record_audit_event(
        runtime.stored(),
        &orbit_store::contract::AuditEventInsertParams {
            execution_id: format!("audit-pr-merge-{phase}"),
            command: "pr_merge".into(),
            subcommand: Some(phase.into()),
            tool_name: None,
            target_type: Some("pull_request".into()),
            target_id: Some(LAND_PR.to_string()),
            role: "system".into(),
            status: AuditEventStatus::Success,
            exit_code: 0,
            duration_ms: 0,
            working_directory: ".".into(),
            arguments_json: Some(detail.to_string()),
            stdout_truncated: None,
            stderr_truncated: None,
            error_message: None,
            host: None,
            pid: std::process::id(),
            session_id: None,
            workspace_id: Some(runtime.base().workspace_id().unwrap()),
            caller_machine_id: None,
            caller_machine_name: None,
            process_machine_id: None,
            process_machine_name: None,
            transport: None,
            effective_capabilities: Default::default(),
            origin_session_id: None,
            mcp_call_id: None,
            lease_id: None,
            task_id: Some(delivery.task.clone()),
            job_run_id: None,
            activity_id: None,
            step_index: None,
        },
    )
    .unwrap();
}

fn a_merge_orbit_sent_is_not_a_merge_by_hand() {
    let sent = "Orbit sent a merge of this pull request";
    for outcome in [None, Some("merged"), Some("ambiguous"), Some("failed")] {
        let delivery = held();
        security_review(&delivery, LAND_HEAD, REVIEWER);
        merge_row(&delivery, "requested", json!({}));
        if let Some(outcome) = outcome {
            merge_row(&delivery, outcome, json!({"merge_not_sent": null}));
        }
        merged_by_hand(&delivery);
        assert_stays_open(&delivery, sent, &format!("audit row {outcome:?}"));
    }

    {
        let completed = held();
        security_review(&completed, LAND_HEAD, REVIEWER);
        let started =
            TaskHistoryEntry::new(Utc::now(), "system", PR_COMPLETION_MUTATION_STARTED_EVENT)
                .with_note(Some(
                    json!({"attempt_id": "a1", "run_id": "jrun-1", "operation": "merge",
                    "pr_number": LAND_PR.to_string()})
                    .to_string(),
                ));
        orbit_core::test_support::EngineHost::new(&completed.fx.runtime)
            .apply_task_automation_update(
                &completed.task,
                TaskAutomationUpdate {
                    append_history: vec![started],
                    ..Default::default()
                },
            )
            .unwrap();
        merged_by_hand(&completed);
        assert_stays_open(&completed, sent, "a completion step's write-ahead record");
    }

    for (outcome, detail) in [
        ("refused", json!({})),
        ("failed", json!({"merge_not_sent": true})),
    ] {
        let delivery = held();
        security_review(&delivery, LAND_HEAD, REVIEWER);
        merge_row(&delivery, "requested", json!({}));
        merge_row(&delivery, outcome, detail);
        merged_by_hand(&delivery);
        assert_closes(&delivery, LAND_HEAD, &format!("Orbit's merge {outcome}"));
    }
}

/// A follower's handed-off delivery under a hold rule, with the forge CLI
/// answering for its open pull request.
struct Follower {
    _path: orbit_common::test_env::ScopedEnv,
    bin: tempfile::TempDir,
    fx: Fixture,
    handoff: Handoff,
}

impl Follower {
    fn new(authority: Authority) -> Self {
        let (path, bin) = provider();
        let rule = "[[completion.hold]]\nname = \"guarded\"\npaths = [\"delivery.txt\"]\n";
        let fx = Fixture::with_config(&format!("{LANDS_ON_BASE}{rule}"));
        let handoff = fx.handed_off(LAND_PR, authority);
        Self {
            _path: path,
            bin,
            fx,
            handoff,
        }
    }

    /// The head the owner accepted from the run.
    fn candidate(&self) -> String {
        accepted_task_handoff(self.fx.runtime.stored(), &self.handoff.claim_id)
            .unwrap()
            .handoff
            .candidate
            .candidate
            .commit
    }

    fn review(&self, head: &str, session: &str, security_review: bool) -> Result<(), OrbitError> {
        let answer = json!({
            "number": LAND_PR, "state": "OPEN", "headRefOid": head, "statusCheckRollup": [],
            "headRefName": format!("orbit/{}-47642870", self.handoff.task),
            "baseRefName": LANDING,
            "url": format!("https://github.com/owner/repository/pull/{LAND_PR}"),
        });
        std::fs::write(self.bin.path().join("pr.json"), answer.to_string()).unwrap();
        request_review(
            &self.fx,
            &self.handoff.task,
            Accept,
            head,
            session,
            security_review,
        )
    }

    fn assert_claim_unchanged(&self, case: &str) {
        self.fx
            .assert_status(&self.handoff.task, TaskStatus::Review, case);
        self.fx
            .assert_phase(&self.handoff.claim_id, HandedOff, case);
    }
}

fn a_security_review_under_a_stopped_claim_closes_a_follower_delivery() {
    {
        let unreviewed = Follower::new(Authority::Stopped);
        let (fx, handoff) = (&unreviewed.fx, &unreviewed.handoff);
        merge_outside_at(fx, handoff, Authority::Stopped, LAND_PR, false);
        assert!(fx.settle_all().is_empty(), "no review");
        unreviewed.assert_claim_unchanged("no review");
        // The claim refuses the sweep's own refusal entry, so the reason is
        // read from the targeted command.
        let refused = task::settle_externally_merged_task(&fx.runtime, &handoff.task)
            .expect_err("no review")
            .to_string();
        let none = "no independent security review covers the merged head";
        assert!(refused.contains(none), "{refused}");
    }

    let reviewed = Follower::new(Authority::Stopped);
    let (fx, handoff) = (&reviewed.fx, &reviewed.handoff);
    let head = reviewed.candidate();
    reviewed
        .review(&head, REVIEWER, true)
        .expect("a stopped claim admits a security review");
    reviewed.assert_claim_unchanged("the review changes no status or claim");
    merge_outside_at(fx, handoff, Authority::Stopped, LAND_PR, false);
    fx.settle_one(&handoff.task);
    fx.assert_status(&handoff.task, TaskStatus::Done, "reviewed");
}

fn an_execution_claim_refuses_every_other_review() {
    let claimed = "execution claim";
    for (authority, session, security_review, head, why) in [
        (Authority::Stopped, REVIEWER, false, None, claimed),
        (
            Authority::Stopped,
            REVIEWER,
            true,
            Some(OTHER_HEAD),
            claimed,
        ),
        (Authority::Unapproved, REVIEWER, true, None, claimed),
    ] {
        let case = format!("{authority:?}, security {security_review}, head {head:?}");
        let follower = Follower::new(authority);
        let head = head.map_or_else(|| follower.candidate(), String::from);
        let error = follower
            .review(&head, session, security_review)
            .expect_err(&case)
            .to_string();
        assert!(error.contains(why), "{case}: {error}");
        follower.assert_claim_unchanged(&case);
    }
}
