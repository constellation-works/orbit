//! `pr.awaiting_approval_label` marks a pull request while only a person's
//! approval is missing: a person is asked, someone other than the author
//! accepted this head, and the required checks passed on it.

use orbit_core::app::task::with_task_write_provenance;
use orbit_core::runtime::task_pr_forge::GhTaskPrForge;
use orbit_types::desktop::{
    DesktopCriterionOutcome, DesktopReviewDecision, DesktopReviewVerdict, DesktopTaskOperation,
    DesktopTaskRequest,
};
use orbit_types::identity::{RecordActor, RecordActorKind};
use orbit_types::task::{
    REVIEW_VERDICT_RECORDED_EVENT, RecordedReviewVerdict, TaskWriteProvenance,
};

use super::auto_landing::delivery_run;
use super::manual_link::{
    link, link_fields, open_pr, operator_command_under_a_scope, operator_session, session,
    session_update,
};
use super::*;

crate::scenario_table!(
    awaiting_approval,
    the_label_follows_an_accepted_verdict_on_the_current_head,
    a_completion_rule_asks_a_person_when_the_workspace_does_not,
    each_missing_condition_keeps_the_label_off,
    only_an_accepted_verdict_of_someone_else_counts,
    an_approved_handoff_loses_the_label,
    an_approved_held_pull_request_stops_waiting_until_a_later_hold,
    a_revoked_handoff_before_first_authorization_loses_the_label,
    a_revoked_handoff_with_a_hold_loses_the_label,
    a_held_stopped_landing_omits_awaiting_approval_when_cache_is_unavailable,
    a_shared_pull_request_keeps_its_label_while_a_sibling_task_is_unread,
    a_pull_request_opened_by_hand_is_reviewed_at_its_linked_head,
    an_operators_link_approves_its_head_and_a_sessions_link_does_not,
    landing_and_closing_take_the_label_off,
    a_failing_label_call_waits_longer_each_time_and_leaves_the_delivery_alone,
    a_changed_state_starts_its_own_request_without_a_wait,
    one_forge_answer_stands_for_five_minutes_unless_the_records_change,
    the_session_that_linked_the_head_is_an_author,
    an_agents_link_from_an_operator_session_is_an_authors_act,
    a_session_recorded_in_both_forms_is_not_independent_of_itself,
    an_id_that_names_no_session_never_proves_independence,
    an_earlier_attempt_never_hides_the_author_of_the_current_one,
    without_a_configured_name_no_label_request_is_sent,
    pill_cache_agrees_without_label_or_forge_reads_on_list,
    github_gets_one_request_per_label_change
);

const ADDED: &str = "+8801 awaiting approval";

const REMOVED: &str = "-8801 awaiting approval";

const NEXT_HEAD: &str = "1111111111111111111111111111111111111111";

const AUTHOR: &str = "author-session";

const REVIEWER: &str = "reviewer-session";

/// The label is configured and a person approves every landing.
const EVERY_LANDING: &str = r#"
[pr]
awaiting_approval_label = "awaiting approval"
[workflow]
distributed_completion = "review"
"#;

/// The label is configured and only a completion rule asks for a person.
const RULES_ONLY: &str = r#"
[pr]
awaiting_approval_label = "awaiting approval"
[workflow]
distributed_completion = "done"
"#;

/// A delivered task in review, with the pull request a verdict reads.
struct Delivery {
    _path: orbit_common::test_env::ScopedEnv,
    bin: tempfile::TempDir,
    fx: Fixture,
    task: String,
    /// Minutes the passes so far have moved the clock.
    minutes: std::cell::Cell<i64>,
}

impl Delivery {
    /// Written and moved to review by [`AUTHOR`].
    fn new(config: &str) -> Self {
        Self::with_pull_requests(config, &[LAND_PR])
    }

    /// A task that names no pull request until someone links one.
    fn opened_by_hand() -> Self {
        Self::with_pull_requests(EVERY_LANDING, &[])
    }

    fn with_pull_requests(config: &str, pull_requests: &[u64]) -> Self {
        let (path, bin) = provider();
        let fx = Fixture::with_config(config);
        let task = fx.add_task("Labelled delivery", TaskStatus::Backlog, pull_requests);
        let delivery = Self {
            _path: path,
            bin,
            fx,
            task,
            minutes: std::cell::Cell::new(0),
        };
        delivery.pull_request("orbit/fixture", "main");
        delivery.head(LAND_HEAD);
        delivery.move_to(InProgress, AUTHOR);
        delivery.move_to(Review, AUTHOR);
        delivery.script_forge();
        delivery
    }

    fn script_forge(&self) {
        self.fx
            .forge
            .script_land(&self.task, &self.fx.base, &[], Mergeable);
    }

    fn move_to(&self, status: TaskStatus, session: &str) {
        as_session(session, || {
            task::update_task_as_human(
                &self.fx.runtime,
                &self.task,
                task::TaskUpdateParams {
                    status: Some(status),
                    execution_summary: Some("Delivered.".into()),
                    ..Default::default()
                },
                "claude".into(),
            )
        })
        .unwrap_or_else(|error| panic!("{status:?}: {error}"));
    }

    fn pull_request(&self, branch: &str, base: &str) {
        std::fs::write(self.bin.path().join("refs"), format!("{branch} {base}")).unwrap();
    }

    /// The pull request's head, as the provider and the forge report it.
    fn head(&self, head: &str) {
        let refs = std::fs::read_to_string(self.bin.path().join("refs")).unwrap();
        let (branch, base) = refs.split_once(' ').unwrap();
        let answer = json!({
            "number": LAND_PR, "state": "OPEN", "headRefName": branch, "headRefOid": head,
            "baseRefName": base, "statusCheckRollup": [],
            "url": format!("https://github.com/owner/repo/pull/{LAND_PR}"),
        });
        std::fs::write(self.bin.path().join("pr.json"), answer.to_string()).unwrap();
        self.fx.forge.move_head(head);
    }

    fn verdict(
        &self,
        decision: DesktopReviewDecision,
        head: &str,
        session: &str,
    ) -> Result<(), OrbitError> {
        let runtime = &self.fx.runtime;
        let access = ToolSessionContext {
            effective_capabilities: [McpCapability::Operator].into(),
            ..Default::default()
        };
        let task = task::get_task(runtime.stored(), &self.task).unwrap();
        let evidence = vec!["execution_summary".to_string()];
        let request = DesktopTaskRequest {
            request_id: format!("{session}-{decision:?}-{head}")
                .replace(|c: char| !c.is_ascii_alphanumeric(), "-"),
            operation: DesktopTaskOperation::Review {
                id: self.task.clone(),
                expected_revision: task::desktop_task_snapshot(runtime, &self.task, &access)
                    .unwrap()
                    .revision,
                complete: false,
                verdict: DesktopReviewVerdict {
                    decision,
                    rationale: "Read the change.".into(),
                    criteria: task
                        .acceptance_criteria
                        .iter()
                        .map(|criterion| DesktopCriterionOutcome {
                            criterion: criterion.clone(),
                            met: true,
                            evidence: evidence.clone(),
                        })
                        .collect(),
                    evidence,
                    expected_run_id: task.job_run_id.clone(),
                    expected_head: Some(head.into()),
                },
            },
        };
        as_session(session, || {
            task::desktop_task_write(runtime, request, None, None, &access).map(|_| ())
        })
    }

    fn accept(&self, head: &str, session: &str) {
        self.verdict(DesktopReviewDecision::Accept, head, session)
            .expect("the verdict is accepted");
    }

    /// An agent session links the open pull request at `head`.
    fn session_links(&self, head: &str, session_id: &str) {
        let fx = &self.fx;
        std::fs::write(
            fx.runtime.base().global_root().join("config.toml"),
            "[machine.delivery]\nagent_link = true\n",
        )
        .unwrap();
        open_pr(fx, LAND_PR, head, &fx.base);
        let mut linking = session(&[McpCapability::Agent]);
        linking.origin_session_id = Some(session_id.into());
        session_update(fx, linking, &self.task, link_fields(LAND_PR, head))
            .expect("a session links the pull request");
    }

    fn verdicts(&self) -> Vec<RecordedReviewVerdict> {
        task::get_task_history(self.fx.runtime.stored(), &self.task)
            .unwrap()
            .iter()
            .filter_map(RecordedReviewVerdict::from_entry)
            .cloned()
            .collect()
    }

    /// The label requests an owner pass sends `minutes` after the last one.
    fn sends_after(&self, minutes: i64, want: &[&str], case: &str) {
        self.minutes.set(self.minutes.get() + minutes);
        let now = Utc::now() + chrono::Duration::minutes(self.minutes.get());
        tick_at(&self.fx, false, false, now);
        assert_eq!(self.fx.forge.take_label_requests(), want, "{case}");
    }

    /// [`Self::sends_after`] once the last forge answer no longer stands.
    fn sends(&self, want: &[&str], case: &str) {
        self.sends_after(6, want, case);
    }

    fn append(&self, entry: TaskHistoryEntry) {
        EngineHost::new(&self.fx.runtime)
            .apply_task_automation_update(
                &self.task,
                TaskAutomationUpdate {
                    append_history: vec![entry],
                    ..TaskAutomationUpdate::default()
                },
            )
            .unwrap();
    }

    fn hold(&self) {
        self.append(
            TaskHistoryEntry::new(Utc::now(), "system", COMPLETION_HELD_EVENT).with_decision(Some(
                TaskDecision::CompletionHeld(CompletionHold {
                    rule: "guarded".into(),
                    field: CompletionHoldField::Paths,
                    pattern: "shared.txt".into(),
                    matched: "shared.txt".into(),
                    matched_task_id: None,
                    run_id: "jrun-held".into(),
                }),
            )),
        );
    }
}

/// A stand-in `gh`, first on `PATH`, that answers pull request reads from a
/// file.
fn provider() -> (orbit_common::test_env::ScopedEnv, tempfile::TempDir) {
    use std::os::unix::fs::PermissionsExt;
    let bin = tempfile::TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let gh = bin.path().join("gh");
    std::fs::write(
        &gh,
        format!(
            "#!/bin/sh\n[ \"$1 $2\" = \"pr view\" ] || {{ echo \"unexpected: gh $*\" >&2; exit 1; }}\n\
             exec cat '{}'\n",
            bin.path().join("pr.json").display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = std::env::join_paths(std::iter::once(bin.path().to_path_buf()).chain(
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()),
    ))
    .unwrap();
    let scoped = orbit_common::test_env::scoped([("PATH", Some(path.to_str().unwrap()))]);
    (scoped, bin)
}

fn set_implementer(fx: &Fixture, task: &str, name: &str) {
    EngineHost::new(&fx.runtime)
        .apply_task_automation_update(
            task,
            TaskAutomationUpdate {
                implemented_by: Some(name.into()),
                ..TaskAutomationUpdate::default()
            },
        )
        .unwrap();
}

fn agent_session(session: &str) -> RecordActor {
    let mut actor = RecordActor::new(RecordActorKind::AgentSession, "claude");
    actor.session_id = Some(session.into());
    actor
}

/// Run `write` as the agent session `session`.
fn as_session<T>(session: &str, write: impl FnOnce() -> T) -> T {
    let provenance = TaskWriteProvenance {
        actor: Some(Box::new(agent_session(session))),
        ..TaskWriteProvenance::new(None, None)
    };
    with_task_write_provenance(provenance, write)
}

fn the_label_follows_an_accepted_verdict_on_the_current_head() {
    let delivery = Delivery::new(EVERY_LANDING);
    delivery.sends(&[], "nobody accepted the head yet");
    delivery.accept(LAND_HEAD, REVIEWER);
    let recorded = delivery.verdicts();
    assert_eq!(recorded.len(), 1, "{recorded:?}");
    assert_eq!(recorded[0].decision, DesktopReviewDecision::Accept);
    assert_eq!(recorded[0].head, LAND_HEAD);
    assert_eq!(
        recorded[0].pull_request,
        format!("https://github.com/owner/repo/pull/{LAND_PR}")
    );
    assert!(!recorded[0].reviewer.is_empty());

    delivery.sends(&[ADDED], "the state begins");
    delivery.sends(&[], "a pass without a change sends nothing");
    delivery.head(NEXT_HEAD);
    delivery.sends(&[REMOVED], "a new head has no review");
    delivery.sends(&[], "the removal is not repeated");
    delivery.accept(NEXT_HEAD, REVIEWER);
    delivery.sends(&[ADDED], "the new head is accepted");
    assert!(delivery.fx.forge.merges().is_empty());
    delivery
        .fx
        .assert_status(&delivery.task, Review, "a sign approves nothing");
}

fn a_completion_rule_asks_a_person_when_the_workspace_does_not() {
    let delivery = Delivery::new(RULES_ONLY);
    delivery.accept(LAND_HEAD, REVIEWER);
    delivery.sends(&[], "nobody is asked to approve this landing");
    delivery.hold();
    delivery.sends(&[ADDED], "a completion rule holds the delivery");
}

fn each_missing_condition_keeps_the_label_off() {
    let delivery = Delivery::new(EVERY_LANDING);
    delivery.accept(LAND_HEAD, REVIEWER);
    let forge = &delivery.fx.forge;
    forge.report_failed_checks(&["Test"]);
    delivery.sends(&[], "a required check failed");
    forge.report_failed_checks(&[]);
    forge.script_pending_checks(&[], &["Test"]);
    delivery.sends(&[], "a required check is running");
    forge.script_pending_checks(&[], &[]);
    forge.report_no_required_checks(true);
    delivery.sends(&[], "no required check has passed");
    forge.report_no_required_checks(false);
    delivery.sends(&[ADDED], "all three hold");
    forge.report_failed_checks(&["Test"]);
    delivery.sends(&[REMOVED], "a check turned red");
    forge.report_failed_checks(&[]);
    delivery
        .verdict(
            DesktopReviewDecision::ChangesRequested,
            LAND_HEAD,
            "second-reviewer",
        )
        .unwrap();
    delivery.sends(&[], "a later verdict asks for changes");
}

fn only_an_accepted_verdict_of_someone_else_counts() {
    let delivery = Delivery::new(EVERY_LANDING);
    let refused = delivery
        .verdict(DesktopReviewDecision::Accept, NEXT_HEAD, REVIEWER)
        .expect_err("a verdict on another head is refused");
    assert!(refused.to_string().contains("head changed"), "{refused}");
    assert!(
        delivery.verdicts().is_empty(),
        "a refused verdict leaves no event"
    );

    delivery.accept(LAND_HEAD, REVIEWER);
    let comment = task::get_task_comments(delivery.fx.runtime.stored(), &delivery.task)
        .unwrap()
        .pop()
        .expect("the verdict's comment")
        .message;
    assert!(comment.contains("desktop_review_verdict="), "{comment}");
    drop(delivery);

    let imitated = Delivery::new(EVERY_LANDING);
    as_session(REVIEWER, || {
        task::update_task_as_human(
            &imitated.fx.runtime,
            &imitated.task,
            task::TaskUpdateParams {
                comment: Some(comment),
                ..Default::default()
            },
            "codex".into(),
        )
    })
    .unwrap();
    assert!(imitated.verdicts().is_empty());
    imitated.sends(&[], "a comment with a verdict's text is no verdict");
    imitated.accept(LAND_HEAD, AUTHOR);
    assert_eq!(imitated.verdicts().len(), 1);
    imitated.sends(&[], "the author's own verdict does not count");
    assert_eq!(
        imitated.fx.forge.reads(),
        0,
        "the forge is not asked before someone else accepted a head"
    );
}

fn the_session_that_linked_the_head_is_an_author() {
    // AUTHOR moved the task; another session wrote the change and links it.
    let delivery = Delivery::opened_by_hand();
    delivery.session_links(LAND_HEAD, "linking-session");
    delivery.accept(LAND_HEAD, "linking-session");
    delivery.sends(&[], "the linking session accepts its own delivery");
    delivery.accept(LAND_HEAD, REVIEWER);
    delivery.sends(&[ADDED], "a session that wrote nothing accepts it");
}

/// A link an agent writes from a session served with operator authority is
/// the author's act, not an approval, so its missing session ID counts.
fn an_agents_link_from_an_operator_session_is_an_authors_act() {
    let delivery = Delivery::opened_by_hand();
    let fx = &delivery.fx;
    open_pr(fx, LAND_PR, LAND_HEAD, &fx.base);
    link(fx, &delivery.task, LAND_PR, LAND_HEAD).expect("the captain links it");
    delivery.accept(LAND_HEAD, REVIEWER);
    delivery.sends(&[], "no session ID tells the linker from the reviewer");
}

/// One process records a session's ID in clear and another its digest, so
/// neither form may pass as a second session.
fn a_session_recorded_in_both_forms_is_not_independent_of_itself() {
    const SESSION: &str = "0a7a2f0e-3c56-4a0e-9d43-6f1f6f0b7c11";
    let digest = orbit_types::identity::session_id_digest(SESSION).unwrap();
    for (linked, accepted) in [(SESSION, digest.as_str()), (&digest, SESSION)] {
        let delivery = Delivery::opened_by_hand();
        delivery.session_links(LAND_HEAD, linked);
        delivery.accept(LAND_HEAD, accepted);
        delivery.sends(&[], "the author accepts its own delivery");
        delivery.accept(LAND_HEAD, REVIEWER);
        delivery.sends(&[ADDED], "another session accepts it");
    }
}

/// A blank or redacted ID tells nobody apart, so the names decide.
fn an_id_that_names_no_session_never_proves_independence() {
    for unnamed in ["", "   ", "[REDACTED_ENV]"] {
        for (author, reviewer) in [(unnamed, unnamed), (unnamed, REVIEWER), (AUTHOR, unnamed)] {
            let case = format!("author {author:?}, reviewer {reviewer:?}");
            let delivery = Delivery::new(EVERY_LANDING);
            for status in [TaskStatus::Backlog, InProgress, Review] {
                delivery.move_to(status, author);
            }
            delivery.accept(LAND_HEAD, reviewer);
            let name = delivery.verdicts()[0].reviewer.clone();
            set_implementer(&delivery.fx, &delivery.task, &name);
            delivery.sends(&[], &case);
            set_implementer(&delivery.fx, &delivery.task, "another-model");
            delivery.sends(&[ADDED], &case);
        }
    }
}

fn an_earlier_attempt_never_hides_the_author_of_the_current_one() {
    let delivery = Delivery::new(EVERY_LANDING);
    delivery.move_to(TaskStatus::Backlog, AUTHOR);
    // The next attempt is a run's: no session, only the implementer's name.
    for status in [InProgress, Review] {
        EngineHost::new(&delivery.fx.runtime)
            .apply_task_automation_update(
                &delivery.task,
                TaskAutomationUpdate {
                    status: Some(status),
                    ..TaskAutomationUpdate::default()
                },
            )
            .unwrap();
    }
    delivery.accept(LAND_HEAD, REVIEWER);
    let reviewer = delivery.verdicts()[0].reviewer.clone();
    set_implementer(&delivery.fx, &delivery.task, &reviewer);
    delivery.sends(&[], "the reviewer bears the implementer's name");
    set_implementer(&delivery.fx, &delivery.task, "another-model");
    delivery.sends(&[ADDED], "another name than the implementer's");
    delivery.accept(LAND_HEAD, AUTHOR);
    delivery.sends(
        &[],
        "a session of the earlier attempt still wrote part of it",
    );
}

fn an_approved_handoff_loses_the_label() {
    let fx = Fixture::with_config(EVERY_LANDING);
    let head = "a".repeat(40);
    let by_session = |session: &str, event: &str| {
        let mut entry = TaskHistoryEntry::new(Utc::now(), "claude", event);
        entry.actor = Some(Box::new(agent_session(session)));
        entry
    };
    let mut started = by_session(AUTHOR, "status_changed");
    started.to_status = Some(InProgress);
    let mut returned = by_session(AUTHOR, "status_changed");
    returned.from_status = Some(InProgress);
    returned.to_status = Some(TaskStatus::Backlog);
    let accepted = by_session(REVIEWER, REVIEW_VERDICT_RECORDED_EVENT).with_decision(Some(
        TaskDecision::ReviewVerdict(RecordedReviewVerdict {
            decision: DesktopReviewDecision::Accept,
            head: head.clone(),
            pull_request: format!("https://github.com/owner/repository/pull/{LAND_PR}"),
            reviewer: "codex".into(),
        }),
    ));
    // An open claim refuses a verdict, so this one came before it.
    // No session names the follower's run, so the names decide.
    *fx.update_before_claim.borrow_mut() = Some(TaskAutomationUpdate {
        append_history: vec![started, returned, accepted],
        implemented_by: Some("claude".into()),
        ..TaskAutomationUpdate::default()
    });
    let handoff = fx.handed_off(LAND_PR, Authority::Unapproved);
    fx.forge.script_land(&handoff.task, LANDING, &[], Mergeable);
    fx.forge.move_head(&head);
    let labels = || {
        task::refresh_awaiting_approval_labels(&fx.runtime, Utc::now()).unwrap();
        fx.forge.take_label_requests()
    };
    assert_eq!(labels(), [ADDED], "the handoff waits for its approval");

    let candidate =
        orbit_core::app::review::accepted_task_handoff(fx.runtime.stored(), &handoff.claim_id)
            .unwrap()
            .handoff
            .candidate;
    let operator = ClaimInvocation::trusted_operator(
        handoff.task.clone(),
        handoff.claim_id.clone(),
        "operator".into(),
    )
    .with_handoff_observation(HandoffObservation {
        footprint_widening: vec![],
        candidate: candidate.clone(),
        required_commands: vec![],
        owner_completion_authority: None,
        review: None,
        known_red: vec![],
        light_delivery: vec![],
    });
    mutate(
        &fx,
        &operator,
        "approve",
        ClaimMutation::ApproveHandoff {
            handoff_id: handoff.handoff_id.clone(),
            candidate,
        },
    )
    .expect("the operator approves the handoff");
    assert_eq!(labels(), [REMOVED], "the approval is no longer missing");
    fx.assert_status(&handoff.task, Review, "the landing has not run yet");
}

fn an_approved_held_pull_request_stops_waiting_until_a_later_hold() {
    use orbit_types::workflow::handoff::{HandoffAuthorizationSource, HeldPullRequest};

    let fx = Fixture::with_config(RULES_ONLY);
    let head = "a".repeat(40);
    let by_session = |session: &str, event: &str| {
        let mut entry = TaskHistoryEntry::new(Utc::now(), "claude", event);
        entry.actor = Some(Box::new(agent_session(session)));
        entry
    };
    let mut started = by_session(AUTHOR, "status_changed");
    started.to_status = Some(InProgress);
    let mut returned = by_session(AUTHOR, "status_changed");
    returned.from_status = Some(InProgress);
    returned.to_status = Some(TaskStatus::Backlog);
    let accepted_verdict = by_session(REVIEWER, REVIEW_VERDICT_RECORDED_EVENT).with_decision(Some(
        TaskDecision::ReviewVerdict(RecordedReviewVerdict {
            decision: DesktopReviewDecision::Accept,
            head: head.clone(),
            pull_request: format!("https://github.com/owner/repository/pull/{LAND_PR}"),
            reviewer: "codex".into(),
        }),
    ));
    *fx.update_before_claim.borrow_mut() = Some(TaskAutomationUpdate {
        append_history: vec![started, returned, accepted_verdict],
        implemented_by: Some("claude".into()),
        ..TaskAutomationUpdate::default()
    });
    let handoff = fx.handed_off(LAND_PR, Authority::Authorized);
    let accepted =
        orbit_core::app::review::accepted_task_handoff(fx.runtime.stored(), &handoff.claim_id)
            .unwrap();
    let candidate = accepted.handoff.candidate.clone();
    let operator = ClaimInvocation::trusted_operator(
        handoff.task.clone(),
        handoff.claim_id.clone(),
        "operator".into(),
    );
    let hold = CompletionHold {
        rule: "guarded".into(),
        field: CompletionHoldField::Paths,
        pattern: "shared.txt".into(),
        matched: "shared.txt".into(),
        matched_task_id: None,
        run_id: "jrun-held".into(),
    };
    let record_hold = |key: &str, recorded: &CompletionHold| {
        let reason = recorded.summary();
        mutate(
            &fx,
            &operator,
            key,
            ClaimMutation::RecordLandingCompletionHold {
                handoff_id: handoff.handoff_id.clone(),
                history: TaskHistoryEntry::new(Utc::now(), "system", COMPLETION_HELD_EVENT)
                    .with_note(Some(reason.clone()))
                    .with_decision(Some(TaskDecision::CompletionHeld(recorded.clone()))),
                comment: reason,
            },
        )
        .unwrap_or_else(|error| panic!("{key}: {error}"));
    };
    mutate(
        &fx,
        &operator,
        "dispatch",
        ClaimMutation::DispatchLanding {
            handoff_id: handoff.handoff_id.clone(),
            job_run_id: None,
        },
    )
    .expect("the owner dispatches the landing");
    mutate(
        &fx,
        &operator,
        "attach-held-run",
        ClaimMutation::DispatchLanding {
            handoff_id: handoff.handoff_id.clone(),
            job_run_id: Some(hold.run_id.clone()),
        },
    )
    .expect("the landing attempt carries the hold's run");
    record_hold("record-hold", &hold);
    mutate(
        &fx,
        &operator,
        "stop-hold",
        ClaimMutation::StopLanding {
            handoff_id: handoff.handoff_id.clone(),
            reason: "held by completion.hold".into(),
            disposition: orbit_store::contract::LandingStopDisposition::Hold,
        },
    )
    .expect("the owner stops the held landing");
    fx.forge.script_land(&handoff.task, LANDING, &[], Mergeable);
    fx.forge.move_head(&head);
    let task = || task::get_task(fx.runtime.stored(), &handoff.task).unwrap();
    let awaited = || task::awaited_approval(&fx.runtime, &task()).unwrap();
    let labels = || {
        task::refresh_awaiting_approval_labels(&fx.runtime, Utc::now()).unwrap();
        fx.forge.take_label_requests()
    };
    assert_eq!(
        awaited(),
        Some(task::AwaitedApproval {
            pull_request: LAND_PR,
            head: head.clone(),
        }),
        "an unapproved hold still asks a person"
    );
    assert_eq!(labels(), [ADDED], "the held handoff waits for a person");

    let attempt = orbit_core::unit::landing::landing_attempts(fx.runtime.stored())
        .unwrap()
        .into_iter()
        .find(|attempt| attempt.handoff_id == handoff.handoff_id)
        .expect("the stopped attempt");
    let observing = operator
        .clone()
        .with_handoff_observation(HandoffObservation {
            candidate: candidate.clone(),
            footprint_widening: vec![],
            required_commands: vec![],
            owner_completion_authority: Some(COMPLETION_POLICY.into()),
            review: None,
            known_red: vec![],
            light_delivery: vec![],
        });
    mutate(
        &fx,
        &observing,
        "approve-held",
        ClaimMutation::ApproveHeldPullRequest {
            handoff_id: handoff.handoff_id.clone(),
            candidate,
            shown: Box::new(HeldPullRequest {
                number: LAND_PR,
                attempt: attempt.attempt,
                hold: hold.clone(),
            }),
        },
    )
    .expect("the operator approves the held pull request");
    let coordination = fx.boundary();
    let authorization = coordination
        .current_landing_authorization(&accepted)
        .unwrap();
    assert!(matches!(
        authorization.source,
        HandoffAuthorizationSource::OwnerPolicy { .. }
    ));
    assert_eq!(
        coordination
            .observe_approved_completion_hold(&authorization)
            .unwrap()
            .as_ref(),
        Some(&hold)
    );
    assert_eq!(
        awaited(),
        None,
        "the approved hold no longer asks a person while the landing is pending"
    );
    assert_eq!(labels(), [REMOVED], "the approval takes the label off");
    fx.assert_status(&handoff.task, Review, "the landing has not finished");

    let later = CompletionHold {
        run_id: "jrun-later".into(),
        ..hold.clone()
    };
    record_hold("record-later-hold", &later);
    assert_eq!(
        coordination
            .observe_approved_completion_hold(&authorization)
            .unwrap()
            .as_ref(),
        Some(&hold),
        "the recorded approval still names the first hold"
    );
    assert_eq!(
        awaited(),
        Some(task::AwaitedApproval {
            pull_request: LAND_PR,
            head,
        }),
        "a later hold asks a person again"
    );
    assert_eq!(labels(), [ADDED], "the later hold puts the label back");
}

fn a_revoked_handoff_before_first_authorization_loses_the_label() {
    let fx = Fixture::with_config(EVERY_LANDING);
    let head = "a".repeat(40);
    let by_session = |session: &str, event: &str| {
        let mut entry = TaskHistoryEntry::new(Utc::now(), "claude", event);
        entry.actor = Some(Box::new(agent_session(session)));
        entry
    };
    let mut started = by_session(AUTHOR, "status_changed");
    started.to_status = Some(InProgress);
    let mut returned = by_session(AUTHOR, "status_changed");
    returned.from_status = Some(InProgress);
    returned.to_status = Some(TaskStatus::Backlog);
    let accepted = by_session(REVIEWER, REVIEW_VERDICT_RECORDED_EVENT).with_decision(Some(
        TaskDecision::ReviewVerdict(RecordedReviewVerdict {
            decision: DesktopReviewDecision::Accept,
            head: head.clone(),
            pull_request: format!("https://github.com/owner/repository/pull/{LAND_PR}"),
            reviewer: "codex".into(),
        }),
    ));
    *fx.update_before_claim.borrow_mut() = Some(TaskAutomationUpdate {
        append_history: vec![started, returned, accepted],
        implemented_by: Some("claude".into()),
        ..TaskAutomationUpdate::default()
    });
    let handoff = fx.handed_off(LAND_PR, Authority::Unapproved);
    fx.forge.script_land(&handoff.task, LANDING, &[], Mergeable);
    fx.forge.move_head(&head);
    assert!(
        fx.runtime
            .stored()
            .stores()
            .tasks()
            .observe_landing_start_request(&handoff.handoff_id)
            .unwrap()
            .is_none(),
        "no landing start request has been recorded yet"
    );
    let labels = || {
        task::refresh_awaiting_approval_labels(&fx.runtime, Utc::now()).unwrap();
        fx.forge.take_label_requests()
    };
    let task_before = task::get_task(fx.runtime.stored(), &handoff.task).unwrap();
    assert_eq!(
        task::awaited_approval(&fx.runtime, &task_before)
            .unwrap()
            .map(|awaited| (awaited.pull_request, awaited.head)),
        Some((LAND_PR, head.clone())),
        "the unapproved handoff awaits approval before revocation"
    );
    assert_eq!(labels(), [ADDED], "the handoff waits for its approval");

    orbit_core::app::review::revoke_handoff_as_operator(
        fx.runtime.host(),
        &handoff.handoff_id,
        &orbit_core::app::review::ExpectedCandidate {
            candidate_commit: head,
            base_commit: "c".repeat(40),
        },
        "operator",
        "no longer landing",
        "operator-revoke",
        "revoke",
    )
    .expect("the operator revokes the unapproved handoff");
    assert!(
        fx.runtime
            .stored()
            .stores()
            .tasks()
            .observe_landing_start_request(&handoff.handoff_id)
            .unwrap()
            .is_none(),
        "revocation leaves the missing landing start request absent"
    );
    let task_after = task::get_task(fx.runtime.stored(), &handoff.task).unwrap();
    assert_eq!(
        task::awaited_approval(&fx.runtime, &task_after).unwrap(),
        None,
        "a handoff revoked before its first authorization no longer awaits approval"
    );
    assert_eq!(labels(), [REMOVED], "revocation takes the label off");
    fx.assert_status(&handoff.task, Review, "the task stays in review");
}

fn a_revoked_handoff_with_a_hold_loses_the_label() {
    let fx = Fixture::with_config(RULES_ONLY);
    let head = "a".repeat(40);
    let by_session = |session: &str, event: &str| {
        let mut entry = TaskHistoryEntry::new(Utc::now(), "claude", event);
        entry.actor = Some(Box::new(agent_session(session)));
        entry
    };
    let mut started = by_session(AUTHOR, "status_changed");
    started.to_status = Some(InProgress);
    let mut returned = by_session(AUTHOR, "status_changed");
    returned.from_status = Some(InProgress);
    returned.to_status = Some(TaskStatus::Backlog);
    let accepted = by_session(REVIEWER, REVIEW_VERDICT_RECORDED_EVENT).with_decision(Some(
        TaskDecision::ReviewVerdict(RecordedReviewVerdict {
            decision: DesktopReviewDecision::Accept,
            head: head.clone(),
            pull_request: format!("https://github.com/owner/repository/pull/{LAND_PR}"),
            reviewer: "codex".into(),
        }),
    ));
    let hold = TaskHistoryEntry::new(Utc::now(), "system", COMPLETION_HELD_EVENT).with_decision(
        Some(TaskDecision::CompletionHeld(CompletionHold {
            rule: "guarded".into(),
            field: CompletionHoldField::Paths,
            pattern: "shared.txt".into(),
            matched: "shared.txt".into(),
            matched_task_id: None,
            run_id: "jrun-held".into(),
        })),
    );
    *fx.update_before_claim.borrow_mut() = Some(TaskAutomationUpdate {
        append_history: vec![started, returned, accepted],
        implemented_by: Some("claude".into()),
        ..TaskAutomationUpdate::default()
    });
    let handoff = fx.handed_off(LAND_PR, Authority::Authorized);
    let operator = ClaimInvocation::trusted_operator(
        handoff.task.clone(),
        handoff.claim_id.clone(),
        "operator".into(),
    );
    mutate(
        &fx,
        &operator,
        "dispatch",
        ClaimMutation::DispatchLanding {
            handoff_id: handoff.handoff_id.clone(),
            job_run_id: None,
        },
    )
    .expect("the owner dispatches the landing");
    mutate(
        &fx,
        &operator,
        "record-hold",
        ClaimMutation::RecordLandingCompletionHold {
            handoff_id: handoff.handoff_id.clone(),
            history: hold,
            comment: "held for review".into(),
        },
    )
    .expect("the owner records the completion hold");
    mutate(
        &fx,
        &operator,
        "stop-hold",
        ClaimMutation::StopLanding {
            handoff_id: handoff.handoff_id.clone(),
            reason: "held by completion.hold".into(),
            disposition: orbit_store::contract::LandingStopDisposition::Hold,
        },
    )
    .expect("the owner stops the held landing");
    fx.forge.script_land(&handoff.task, LANDING, &[], Mergeable);
    fx.forge.move_head(&head);
    let labels = || {
        task::refresh_awaiting_approval_labels(&fx.runtime, Utc::now()).unwrap();
        fx.forge.take_label_requests()
    };
    assert_eq!(labels(), [ADDED], "the held handoff waits for a person");

    orbit_core::app::review::revoke_handoff_as_operator(
        fx.runtime.host(),
        &handoff.handoff_id,
        &orbit_core::app::review::ExpectedCandidate {
            candidate_commit: head,
            base_commit: "c".repeat(40),
        },
        "operator",
        "no longer landing",
        "operator-revoke",
        "revoke",
    )
    .expect("the operator revokes the handoff");
    let task = task::get_task(fx.runtime.stored(), &handoff.task).unwrap();
    assert_eq!(
        task::awaited_approval(&fx.runtime, &task).unwrap(),
        None,
        "a revoked handoff no longer waits for approval even with a hold"
    );
    assert_eq!(labels(), [REMOVED], "revocation takes the label off");
    fx.assert_status(&handoff.task, Review, "the task stays in review");
}

fn a_held_stopped_landing_omits_awaiting_approval_when_cache_is_unavailable() {
    let fx = Fixture::with_config("[workflow]\ndistributed_completion = \"done\"\n");
    let head = "a".repeat(40);
    let by_session = |session: &str, event: &str| {
        let mut entry = TaskHistoryEntry::new(Utc::now(), "claude", event);
        entry.actor = Some(Box::new(agent_session(session)));
        entry
    };
    let mut started = by_session(AUTHOR, "status_changed");
    started.to_status = Some(InProgress);
    let mut returned = by_session(AUTHOR, "status_changed");
    returned.from_status = Some(InProgress);
    returned.to_status = Some(TaskStatus::Backlog);
    let accepted = by_session(REVIEWER, REVIEW_VERDICT_RECORDED_EVENT).with_decision(Some(
        TaskDecision::ReviewVerdict(RecordedReviewVerdict {
            decision: DesktopReviewDecision::Accept,
            head: head.clone(),
            pull_request: format!("https://github.com/owner/repository/pull/{LAND_PR}"),
            reviewer: "codex".into(),
        }),
    ));
    let hold = TaskHistoryEntry::new(Utc::now(), "system", COMPLETION_HELD_EVENT).with_decision(
        Some(TaskDecision::CompletionHeld(CompletionHold {
            rule: "guarded".into(),
            field: CompletionHoldField::Paths,
            pattern: "shared.txt".into(),
            matched: "shared.txt".into(),
            matched_task_id: None,
            run_id: "jrun-held".into(),
        })),
    );
    *fx.update_before_claim.borrow_mut() = Some(TaskAutomationUpdate {
        append_history: vec![started, returned, accepted],
        implemented_by: Some("claude".into()),
        ..TaskAutomationUpdate::default()
    });
    let handoff = fx.handed_off(LAND_PR, Authority::Authorized);
    let operator = ClaimInvocation::trusted_operator(
        handoff.task.clone(),
        handoff.claim_id.clone(),
        "operator".into(),
    );
    mutate(
        &fx,
        &operator,
        "dispatch",
        ClaimMutation::DispatchLanding {
            handoff_id: handoff.handoff_id.clone(),
            job_run_id: Some("jrun-held".into()),
        },
    )
    .expect("the owner dispatches the landing");
    mutate(
        &fx,
        &operator,
        "record-hold",
        ClaimMutation::RecordLandingCompletionHold {
            handoff_id: handoff.handoff_id.clone(),
            history: hold,
            comment: "held for review".into(),
        },
    )
    .expect("the owner records the completion hold");
    mutate(
        &fx,
        &operator,
        "stop-hold",
        ClaimMutation::StopLanding {
            handoff_id: handoff.handoff_id.clone(),
            reason: "held by completion.hold".into(),
            disposition: orbit_store::contract::LandingStopDisposition::Hold,
        },
    )
    .expect("the owner stops the held landing");

    let console_claim = || {
        orbit_core::app::review::distributed_claim_console(&fx.runtime).unwrap()["claims"]
            .as_array()
            .unwrap()
            .iter()
            .find(|claim| claim["claim_id"].as_str() == Some(handoff.claim_id.as_str()))
            .cloned()
            .expect("handed-off claim in console")
    };
    let pill = || {
        let row = task::get_task_row(fx.runtime.stored(), &handoff.task).unwrap();
        task::cached_awaited_approval(&fx.runtime, &row.task, &row.history)
    };
    let labels_path = fx
        .runtime
        .base()
        .paths()
        .state_dir
        .join("awaiting-approval-labels.json");

    // 1. Missing cache (before first refresh): omit awaiting_approval and show no pill.
    assert!(!labels_path.exists());
    let claim = console_claim();
    assert_eq!(claim["handoff"]["landing"]["state"], "stopped");
    assert_eq!(claim["handoff"]["landing"]["job_run_id"], "jrun-held");
    assert!(
        claim.get("awaiting_approval").is_none(),
        "missing cache must omit awaiting_approval instead of emitting null: {claim}"
    );
    assert_eq!(pill(), None, "missing cache must not show pill");

    // 2. Unreadable cache: omit awaiting_approval and show no pill.
    std::fs::create_dir_all(labels_path.parent().unwrap()).unwrap();
    std::fs::write(&labels_path, "{not-json").unwrap();
    let claim = console_claim();
    assert!(
        claim.get("awaiting_approval").is_none(),
        "unreadable cache must omit awaiting_approval instead of emitting null: {claim}"
    );
    assert_eq!(pill(), None, "unreadable cache must not show pill");
    std::fs::remove_file(&labels_path).unwrap();

    // 3. Failed forge read (Answer::Unread): omit awaiting_approval and show no pill.
    fx.forge.move_head(&head);
    fx.forge
        .script_land(&handoff.task, LANDING, &[Unknown], Mergeable);
    task::refresh_awaiting_approval(&fx.runtime, Utc::now()).unwrap();
    let claim = console_claim();
    assert!(
        claim.get("awaiting_approval").is_none(),
        "unread forge observation must omit awaiting_approval instead of emitting null: {claim}"
    );
    assert_eq!(pill(), None, "unread forge observation must not show pill");

    // 4. Green checks and accepted verdict: emit matching hold payload in both places.
    fx.forge.script_land(&handoff.task, LANDING, &[], Mergeable);
    task::refresh_awaiting_approval(&fx.runtime, Utc::now() + chrono::Duration::minutes(6))
        .unwrap();
    let expected = json!({
        "pull_request": LAND_PR,
        "head": head,
        "way": "hold",
    });
    assert_eq!(console_claim()["awaiting_approval"], expected);
    assert_eq!(pill(), Some(expected));

    // 5. Revoked/invalidated attempt: omit awaiting_approval and retain revoked classification.
    orbit_core::app::review::revoke_handoff_as_operator(
        fx.runtime.host(),
        &handoff.handoff_id,
        &orbit_core::app::review::ExpectedCandidate {
            candidate_commit: head,
            base_commit: "c".repeat(40),
        },
        "operator",
        "no longer landing",
        "operator-revoke",
        "revoke",
    )
    .expect("the operator revokes the held handoff");
    let claim = console_claim();
    assert_eq!(claim["handoff"]["authority"]["state"], "revoked");
    assert!(
        claim.get("awaiting_approval").is_none(),
        "revoked handoff must omit awaiting_approval: {claim}"
    );
    assert_eq!(pill(), None, "revoked handoff must not show pill");
    fx.assert_status(&handoff.task, Review, "the task stays in review");
}

fn a_shared_pull_request_keeps_its_label_while_a_sibling_task_is_unread() {
    let delivery = Delivery::new(EVERY_LANDING);
    let sibling_id = delivery
        .fx
        .add_task("Shared sibling", TaskStatus::Backlog, &[LAND_PR]);
    let move_task = |id: &str, status: TaskStatus| {
        as_session(AUTHOR, || {
            task::update_task_as_human(
                &delivery.fx.runtime,
                id,
                task::TaskUpdateParams {
                    status: Some(status),
                    execution_summary: Some("Delivered.".into()),
                    ..Default::default()
                },
                "claude".into(),
            )
        })
        .unwrap();
    };
    let verdict_for = |id: &str, decision: DesktopReviewDecision, session: &str| {
        let runtime = &delivery.fx.runtime;
        let access = ToolSessionContext {
            effective_capabilities: [McpCapability::Operator].into(),
            ..Default::default()
        };
        let task = task::get_task(runtime.stored(), id).unwrap();
        let evidence = vec!["execution_summary".to_string()];
        let request = DesktopTaskRequest {
            request_id: format!("{id}-{session}-{decision:?}"),
            operation: DesktopTaskOperation::Review {
                id: id.into(),
                expected_revision: task::desktop_task_snapshot(runtime, id, &access)
                    .unwrap()
                    .revision,
                complete: false,
                verdict: DesktopReviewVerdict {
                    decision,
                    rationale: "Read the change.".into(),
                    criteria: task
                        .acceptance_criteria
                        .iter()
                        .map(|criterion| DesktopCriterionOutcome {
                            criterion: criterion.clone(),
                            met: true,
                            evidence: evidence.clone(),
                        })
                        .collect(),
                    evidence,
                    expected_run_id: task.job_run_id.clone(),
                    expected_head: Some(LAND_HEAD.into()),
                },
            },
        };
        as_session(session, || {
            task::desktop_task_write(runtime, request, None, None, &access).map(|_| ())
        })
        .unwrap();
    };
    move_task(&sibling_id, InProgress);
    move_task(&sibling_id, Review);
    delivery.accept(LAND_HEAD, REVIEWER);
    verdict_for(&sibling_id, DesktopReviewDecision::Accept, REVIEWER);
    delivery.sends(
        &[ADDED, ADDED],
        "both waiting siblings add the shared label",
    );

    delivery
        .verdict(
            DesktopReviewDecision::ChangesRequested,
            LAND_HEAD,
            "second-reviewer",
        )
        .unwrap();
    delivery
        .fx
        .forge
        .script_land(&sibling_id, &delivery.fx.base, &[Unknown], Mergeable);
    delivery.sends(
        &[],
        "an unread sibling keeps the shared label on the pull request",
    );
    delivery.sends(&[], "recovery keeps the shared label without re-adding it");
    verdict_for(
        &sibling_id,
        DesktopReviewDecision::ChangesRequested,
        "second-reviewer",
    );
    delivery.sends(
        &[REMOVED],
        "the last waiting sibling removes the shared label",
    );
}

fn a_pull_request_opened_by_hand_is_reviewed_at_its_linked_head() {
    let delivery = Delivery::opened_by_hand();
    let fx = &delivery.fx;
    let refused = delivery
        .verdict(DesktopReviewDecision::Accept, LAND_HEAD, REVIEWER)
        .expect_err("no pull request is linked yet");
    assert!(refused.to_string().contains("head changed"), "{refused}");
    delivery.session_links(LAND_HEAD, AUTHOR);
    delivery.accept(LAND_HEAD, REVIEWER);
    assert_eq!(delivery.verdicts()[0].head, LAND_HEAD);
    delivery.sends(&[ADDED], "accepted at the linked head");

    delivery.head(NEXT_HEAD);
    let refused = delivery
        .verdict(DesktopReviewDecision::Accept, NEXT_HEAD, REVIEWER)
        .expect_err("the link names the earlier head");
    assert!(
        refused.to_string().contains("link its current head"),
        "{refused}"
    );
    delivery.sends(&[REMOVED], "a new head has no review");
    fx.assert_status(&delivery.task, Review, "a verdict closes nothing");
}

fn an_operators_link_approves_its_head_and_a_sessions_link_does_not() {
    let delivery = Delivery::new(EVERY_LANDING);
    let fx = &delivery.fx;
    delivery.accept(LAND_HEAD, REVIEWER);
    delivery.session_links(LAND_HEAD, AUTHOR);
    delivery.sends(&[ADDED], "a session's link approves nothing");
    let mut captain = operator_session();
    captain.origin_session_id = Some("captain-session".into());
    session_update(fx, captain, &delivery.task, link_fields(LAND_PR, LAND_HEAD))
        .expect("the captain links it");
    delivery.sends(&[], "a link an agent writes approves nothing either");
    operator_command_under_a_scope(fx, &delivery.task, link_fields(LAND_PR, LAND_HEAD))
        .expect("the operator links it themself");
    delivery.sends(&[REMOVED], "the operator approved this head");
    delivery.hold();
    delivery.sends(&[ADDED], "a link does not end a hold");
}

fn landing_and_closing_take_the_label_off() {
    let landed = Delivery::new(EVERY_LANDING);
    landed.accept(LAND_HEAD, REVIEWER);
    landed.sends(&[ADDED], "waits for a person");
    delivery_run(&landed.fx, &landed.task, "done", JobRunState::Success, None);
    landed.sends(&[REMOVED], "the owner landed it");
    landed.fx.assert_done(&landed.task, "landed");
    drop(landed);

    let closed = Delivery::new(EVERY_LANDING);
    closed.accept(LAND_HEAD, REVIEWER);
    closed.sends(&[ADDED], "waits for a person");
    closed.fx.forge.0.lock().unwrap().land_pull = None;
    closed.sends(&[REMOVED], "the pull request is closed");
}

fn a_failing_label_call_waits_longer_each_time_and_leaves_the_delivery_alone() {
    let delivery = Delivery::new(EVERY_LANDING);
    delivery.accept(LAND_HEAD, REVIEWER);
    let refuse = |reason: Option<&str>| {
        delivery.fx.forge.0.lock().unwrap().label_refusal = reason.map(str::to_string);
    };
    refuse(Some("label calls are refused"));
    delivery.sends_after(0, &[ADDED], "refused");
    delivery.sends_after(1, &[], "the next pass waits");
    delivery.sends_after(5, &[ADDED], "tried again after five minutes");
    delivery.sends_after(6, &[], "the second wait is longer");
    delivery.sends_after(5, &[ADDED], "tried again after ten minutes");
    for _ in 0..6 {
        // The fixture's read budget is meant for one landing.
        delivery.fx.forge.0.lock().unwrap().reads = 0;
        delivery.sends_after(121, &[ADDED], "never later than two hours");
    }
    refuse(None);
    delivery.sends_after(121, &[ADDED], "confirmed");
    delivery.sends(&[], "settled");

    refuse(Some("label calls are refused"));
    delivery_run(
        &delivery.fx,
        &delivery.task,
        "done",
        JobRunState::Success,
        None,
    );
    delivery.sends_after(1, &[REMOVED], "the removal starts without a wait");
    delivery
        .fx
        .assert_done(&delivery.task, "landed despite the refusal");
    refuse(None);
    delivery.sends_after(1, &[], "a refused removal waits too");
    delivery.sends(&[REMOVED], "removed after the task left review");
    delivery.sends(&[], "settled");
}

fn a_changed_state_starts_its_own_request_without_a_wait() {
    let delivery = Delivery::new(EVERY_LANDING);
    delivery.accept(LAND_HEAD, REVIEWER);
    delivery.sends(&[ADDED], "waits for a person");
    delivery.fx.forge.0.lock().unwrap().label_refusal = Some("refused".into());
    delivery.fx.forge.report_failed_checks(&["Test"]);
    delivery.sends(&[REMOVED], "a check turned red");
    delivery.fx.forge.report_failed_checks(&[]);
    delivery.fx.forge.0.lock().unwrap().label_refusal = None;
    delivery.sends(
        &[ADDED],
        "green again: the label may be off, so it is asked for once more",
    );
    delivery.sends(&[], "settled");
}

fn one_forge_answer_stands_for_five_minutes_unless_the_records_change() {
    let delivery = Delivery::new(EVERY_LANDING);
    delivery.accept(LAND_HEAD, REVIEWER);
    delivery.sends(&[ADDED], "waits for a person");
    assert_eq!(delivery.fx.forge.reads(), 1);
    for _ in 0..4 {
        delivery.sends_after(1, &[], "unchanged");
    }
    assert_eq!(delivery.fx.forge.reads(), 1, "the first answer stands");
    delivery.sends_after(1, &[], "unchanged");
    assert_eq!(delivery.fx.forge.reads(), 2, "five minutes are over");
    delivery
        .verdict(
            DesktopReviewDecision::ChangesRequested,
            LAND_HEAD,
            "second-reviewer",
        )
        .unwrap();
    delivery.sends_after(1, &[REMOVED], "a new verdict counts at once");
}

fn without_a_configured_name_no_label_request_is_sent() {
    let delivery = Delivery::new("[workflow]\ndistributed_completion = \"review\"\n");
    delivery.accept(LAND_HEAD, REVIEWER);
    // Calling the label-only entry point without a configured name reads nothing.
    task::refresh_awaiting_approval_labels(&delivery.fx.runtime, Utc::now()).unwrap();
    assert_eq!(
        delivery.fx.forge.take_label_requests(),
        Vec::<String>::new()
    );
    assert_eq!(delivery.fx.forge.reads(), 0);
    // The sweep pass still refreshes the cached state for the dashboard pill,
    // without sending any label request.
    delivery.sends(&[], "no label is configured");
    let reads_after_sweep = delivery.fx.forge.reads();
    assert_eq!(reads_after_sweep, 1);
    let row = task::get_task_row(delivery.fx.runtime.stored(), &delivery.task).unwrap();
    assert_eq!(
        task::cached_awaited_approval(&delivery.fx.runtime, &row.task, &row.history),
        Some(json!({
            "pull_request": LAND_PR,
            "head": LAND_HEAD,
            "way": "review",
        })),
        "the dashboard pill cache works even when no label is configured"
    );
    assert_eq!(
        delivery.fx.forge.reads(),
        reads_after_sweep,
        "reading the cached state sends no request to GitHub"
    );
    let awaited = task::awaited_approval(&delivery.fx.runtime, &row.task)
        .unwrap()
        .expect("the state itself does not depend on the label");
    assert_eq!(
        (awaited.pull_request, awaited.head.as_str()),
        (LAND_PR, LAND_HEAD)
    );
}

/// The label keeps the others on the pull request, its name is one path
/// segment, and a label that is already gone counts as removed.
fn pill_cache_agrees_without_label_or_forge_reads_on_list() {
    // 1. No label configured: refresh_awaiting_approval populates cache without label requests.
    let no_label = Delivery::new("[workflow]\ndistributed_completion = \"review\"\n");
    no_label.accept(LAND_HEAD, REVIEWER);
    task::refresh_awaiting_approval(&no_label.fx.runtime, Utc::now()).unwrap();
    assert_eq!(
        no_label.fx.forge.take_label_requests(),
        Vec::<String>::new()
    );
    let reads_after_sweep = no_label.fx.forge.reads();
    assert_eq!(reads_after_sweep, 1);

    let row = task::get_task_row(no_label.fx.runtime.stored(), &no_label.task).unwrap();
    let map = task::awaiting_approval_state_map(&no_label.fx.runtime, std::slice::from_ref(&row));
    assert_eq!(
        map.get(&no_label.task),
        Some(&json!({
            "pull_request": LAND_PR,
            "head": LAND_HEAD,
            "way": "review",
        })),
        "pill cache agrees even with no label configured"
    );
    assert_eq!(
        task::cached_awaited_approval(&no_label.fx.runtime, &row.task, &row.history),
        map.get(&no_label.task).cloned()
    );
    assert_eq!(
        no_label.fx.forge.reads(),
        reads_after_sweep,
        "reading the task list state sends no request to GitHub"
    );

    // 2. Reading Read::Rows (list projection) includes awaiting_approval with zero forge reads.
    let core = orbit_core::composition::core_for_command(no_label.fx.runtime.clone());
    let rows = task::exec(
        &core,
        task::Command::Read(task::Read::Rows(Box::new(task::RowsRead {
            rows: vec![row],
            riskiness: None,
        }))),
    )
    .unwrap()
    .into_rows()
    .unwrap();
    assert_eq!(
        rows[0]["awaiting_approval"],
        json!({
            "pull_request": LAND_PR,
            "head": LAND_HEAD,
            "way": "review",
        })
    );
    assert_eq!(no_label.fx.forge.reads(), reads_after_sweep);

    // 3. Adding a completion hold switches way to "hold" immediately without a forge read.
    no_label.hold();
    let held_row = task::get_task_row(no_label.fx.runtime.stored(), &no_label.task).unwrap();
    assert_eq!(
        task::cached_awaited_approval(&no_label.fx.runtime, &held_row.task, &held_row.history),
        Some(json!({
            "pull_request": LAND_PR,
            "head": LAND_HEAD,
            "way": "hold",
        }))
    );
    assert_eq!(no_label.fx.forge.reads(), reads_after_sweep);
    drop(no_label);

    // 4. With label configured, label, awaited_approval and pill cache agree across states.
    let labelled = Delivery::new(EVERY_LANDING);
    labelled.accept(LAND_HEAD, REVIEWER);
    labelled.hold();
    task::refresh_awaiting_approval(&labelled.fx.runtime, Utc::now()).unwrap();
    assert_eq!(labelled.fx.forge.take_label_requests(), [ADDED]);
    let reads = labelled.fx.forge.reads();
    let row = task::get_task_row(labelled.fx.runtime.stored(), &labelled.task).unwrap();
    assert_eq!(
        task::cached_awaited_approval(&labelled.fx.runtime, &row.task, &row.history),
        Some(json!({
            "pull_request": LAND_PR,
            "head": LAND_HEAD,
            "way": "hold",
        }))
    );
    // Pending/failed checks remove both label and pill on next sweep.
    labelled.fx.forge.report_failed_checks(&["Test"]);
    labelled.sends(&[REMOVED], "failed checks remove the label");
    assert_eq!(
        task::cached_awaited_approval(&labelled.fx.runtime, &row.task, &row.history),
        None,
        "failed checks clear pill state"
    );
    // Green again restores both.
    labelled.fx.forge.report_failed_checks(&[]);
    labelled.sends(&[ADDED], "green checks restore the label");
    assert!(task::cached_awaited_approval(&labelled.fx.runtime, &row.task, &row.history).is_some());
    // A new head pushed clears both on next sweep.
    labelled.head(NEXT_HEAD);
    labelled.sends(&[REMOVED], "new head removes the label");
    assert_eq!(
        task::cached_awaited_approval(&labelled.fx.runtime, &row.task, &row.history),
        None,
        "new head clears pill state"
    );
    // Closing the task clears pill immediately without waiting for sweep.
    labelled.head(LAND_HEAD);
    labelled.sends(&[ADDED], "restored head restores the label");
    let reads_before_close = labelled.fx.forge.reads();
    labelled.move_to(TaskStatus::Done, AUTHOR);
    let closed_row = task::get_task_row(labelled.fx.runtime.stored(), &labelled.task).unwrap();
    assert_eq!(
        task::cached_awaited_approval(&labelled.fx.runtime, &closed_row.task, &closed_row.history),
        None,
        "closing clears pill state immediately"
    );
    assert_eq!(labelled.fx.forge.reads(), reads_before_close);
    assert!(reads > 0);
}

fn github_gets_one_request_per_label_change() {
    use std::os::unix::fs::PermissionsExt;
    let scratch = tempfile::TempDir::new().unwrap();
    let gh = scratch.path().join("gh");
    std::fs::write(
        &gh,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\n\
             case \"$*\" in *'--method DELETE'*) echo 'gh: Label does not exist (HTTP 404)' >&2; exit 1 ;; esac\n",
            scratch.path().join("calls").display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    let home = scratch.path().display().to_string();
    let env = orbit_common::Env::from_vars([
        ("PATH".to_string(), format!("{home}:/usr/bin:/bin")),
        ("HOME".to_string(), home),
    ]);
    let forge = GhTaskPrForge::new(&env);
    let label = "needs: yes/no?";
    forge
        .add_pull_request_label(scratch.path(), LAND_PR, label)
        .unwrap();
    forge
        .remove_pull_request_label(scratch.path(), LAND_PR, label)
        .expect("a label that is not there is removed");
    for name in ["", " ", ".", "..", "two\nlines"] {
        forge
            .remove_pull_request_label(scratch.path(), LAND_PR, name)
            .expect_err("a name that is no single path segment sends nothing");
    }
    let calls = std::fs::read_to_string(scratch.path().join("calls")).unwrap();
    let labels = "api repos/{owner}/{repo}/issues/8801/labels";
    assert_eq!(
        calls.lines().collect::<Vec<_>>(),
        [
            format!("{labels} --method POST --silent --raw-field labels[]={label}"),
            format!("{labels}/needs%3A%20yes%2Fno%3F --method DELETE --silent"),
        ]
    );
}
