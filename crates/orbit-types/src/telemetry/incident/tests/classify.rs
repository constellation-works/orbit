// Admitted unit test: combinatorial pure logic over the doctor surface and its
// message shapes — which side of "completed with findings" versus "crashed"
// a message-bearing row lands on — and which rows are deferrals, not failures.
use crate::telemetry::AuditEventStatus;
use crate::telemetry::incident::classify_failure;
use crate::telemetry::incident::types::FailureClass;
use crate::telemetry::incident::types::{DOCTOR_FINDINGS_MESSAGE_PREFIX, RUN_DEFERRED_SURFACE};

#[test]
fn auto_fix_stops_are_expected_but_genuine_pr_complete_failures_stay_unexpected() {
    let held_stop = "execution failed: deterministic action pr_complete refused: \
                     auto_fix_stopped: pull request #42 cannot be repaired automatically \
                     (required checks have not all concluded)";
    assert_eq!(
        classify_failure(
            "job run-pipeline-worker",
            AuditEventStatus::Failure,
            Some(held_stop),
        ),
        FailureClass::Expected,
        "an auto-fix stop is a documented hold even when its audit row has failure status"
    );

    let verified_live_completion_refusal = "task 'ORB-28367' cannot move to done while linked run \
                                            'jrun-20261125-095834' has a verified-live owner";
    assert_eq!(
        classify_failure(
            "task.mutation",
            AuditEventStatus::Failure,
            Some(verified_live_completion_refusal),
        ),
        FailureClass::Expected,
        "the verified-live completion guard is an expected refusal even when its audit row has failure status"
    );

    let genuine_failure = "execution failed: deterministic action pr_complete failed: \
                          database unavailable";
    assert_eq!(
        classify_failure(
            "job run-pipeline-worker",
            AuditEventStatus::Failure,
            Some(genuine_failure),
        ),
        FailureClass::Unexpected,
        "a pr_complete failure without the hold marker must remain unexpected"
    );
}

#[test]
fn check_repair_and_footprint_holds_are_expected_but_forge_gaps_and_quotes_stay_unexpected() {
    // [ORB-33592] An admitted check repair that ran recovery without repairing
    // the head holds the run (`delivery_repair_dispatched`); the audit row
    // keeps the refusal text, not the typed code.
    // The production hold text, as the engine renders it before appending the
    // original diagnostic (`hold_unrepaired_check_repair`).
    let check_repair_sentence = "admitted check repair ran step_failure_recovery and it did not \
                                 repair the head; the run holds. The admission remains recorded \
                                 and spends one repair attempt. Inspect the recovery attempt; \
                                 because this held run is terminal, starting a new authorized \
                                 delivery run on the same head admits another repair attempt \
                                 while per-PR budget remains, or repair and publish a new head, \
                                 then start a new delivery attempt. Exhausting the per-PR budget \
                                 fails the run.";
    let check_repair_hold = format!(
        "execution failed: deterministic action `pr_complete` refused: {check_repair_sentence}"
    );
    assert_eq!(
        classify_failure(
            "job run-pipeline-worker",
            AuditEventStatus::Failure,
            Some(&check_repair_hold),
        ),
        FailureClass::Expected,
        "an unrepaired admitted check repair is a documented hold even when its audit row has failure status"
    );
    let check_repair_with_denial_diagnostic = format!(
        "{check_repair_hold} Original CI evidence: Permission denied while fetching the dependency."
    );
    assert_eq!(
        classify_failure(
            "job run-pipeline-worker",
            AuditEventStatus::Failure,
            Some(&check_repair_with_denial_diagnostic),
        ),
        FailureClass::Expected,
        "denial wording in the original CI evidence does not change an unrepaired check-repair hold"
    );

    // [ORB-33592] A resumed published delivery whose context locks stayed held
    // past its wait holds the run (`footprint_unavailable`) for a later
    // admission; the audit row keeps the message prefix, not the typed code.
    let footprint_hold = "execution failed: footprint_unavailable: `task_pr_pipeline` may \
                          edit the resumed published delivery only once its context locks \
                          are free, and after 3600s they are still held: foo held by ORB-1";
    assert_eq!(
        classify_failure(
            "job run-pipeline-worker",
            AuditEventStatus::Failure,
            Some(footprint_hold),
        ),
        FailureClass::Expected,
        "a footprint wait that expired while locks were held is a documented hold even when its audit row has failure status"
    );
    let footprint_with_denial_path =
        format!("{footprint_hold}; conflicting selector: fixtures/permission denied.txt");
    assert_eq!(
        classify_failure(
            "job run-pipeline-worker",
            AuditEventStatus::Failure,
            Some(&footprint_with_denial_path),
        ),
        FailureClass::Expected,
        "denial wording in a conflicting filename does not change a footprint hold"
    );

    // Forge-read gaps stay unexpected by ORB-30063, even as a `pr_complete`
    // refusal on the same surface.
    let forge_gap = "execution failed: deterministic action pr_complete refused: \
                     delivery_forge_observation_unavailable: pull request #42 has no \
                     workflow run and no run of any required check: TLS handshake timeout";
    assert_eq!(
        classify_failure(
            "job run-pipeline-worker",
            AuditEventStatus::Failure,
            Some(forge_gap),
        ),
        FailureClass::Unexpected,
        "a forge-observation gap is not a documented hold"
    );

    // [ORB-34034] The hold must lead the refusal: a forge-read gap whose
    // transport cause quotes the check-repair hold is still a forge-read gap.
    let forge_gap_quoting_hold = format!(
        "execution failed: deterministic action `pr_complete` refused: \
         delivery_forge_observation_unavailable: completion could not read the forge before \
         sending a merge or auto-merge request (private automation VCS pr.status failed: TLS \
         handshake timeout; {check_repair_sentence}); no merge or auto-merge request was sent; \
         the task stays in review and resuming the held run reads the forge again"
    );
    assert_eq!(
        classify_failure(
            "job run-pipeline-worker",
            AuditEventStatus::Failure,
            Some(&forge_gap_quoting_hold),
        ),
        FailureClass::Unexpected,
        "a forge-observation gap that quotes a check-repair hold is not a documented hold"
    );

    let unrelated_pr_complete = "execution failed: deterministic action pr_complete failed: \
                                 database unavailable";
    assert_eq!(
        classify_failure(
            "job run-pipeline-worker",
            AuditEventStatus::Failure,
            Some(unrelated_pr_complete),
        ),
        FailureClass::Unexpected,
        "a pr_complete failure without a hold shape must remain unexpected"
    );

    // A failure that merely quotes the footprint prefix inside another
    // failure's text is not the hold.
    let quoted = "execution failed: plugin tool 'locks.refresh' exited with 1: retry after \
                  footprint_unavailable: refresh worker failed";
    assert_eq!(
        classify_failure(
            "job run-pipeline-worker",
            AuditEventStatus::Failure,
            Some(quoted)
        ),
        FailureClass::Unexpected,
        "a quoted footprint prefix inside another failure stays unexpected"
    );

    assert_eq!(
        classify_failure(
            "job run-pipeline-worker",
            AuditEventStatus::Denied,
            Some("footprint_unavailable: wait expired; permission denied"),
        ),
        FailureClass::Denied,
        "explicit denied status remains higher priority than a hold-shaped message"
    );

    // [ORB-39178] `OrbitError::CapabilityRefused` renders `destination capability
    // refused: ...`; recorded with failure status it is a denial, not a fault.
    // [ORB-39216] It must lead the primary error (past dispatch/refusal
    // wrappers) so paths or quoted errors stay unexpected.
    let capability_refusal =
        "destination capability refused: viewing shadow agreement requires the operator";
    for message in [
        "policy denied: operation is not permitted",
        "capability denied: required capability is missing",
        "permission denied: access is restricted",
        capability_refusal,
    ] {
        assert_eq!(
            classify_failure(
                "job run-pipeline-worker",
                AuditEventStatus::Failure,
                Some(message)
            ),
            FailureClass::Denied,
            "a genuine denial message remains denied: {message}"
        );
    }
    for wrapped in [
        format!("execution failed: {capability_refusal}"),
        format!("v2 job dispatch: {capability_refusal}"),
        format!("deterministic action candidate_resume failed: {capability_refusal}"),
        format!(
            "execution failed: v2 job dispatch: deterministic action `candidate_validate` \
             failed: execution failed: {capability_refusal}"
        ),
        format!(
            "execution failed: deterministic action `candidate_resume` refused: \
             {capability_refusal}"
        ),
        format!(
            "execution failed: deterministic action `candidate_resume` refused: \
             execution failed: {capability_refusal}"
        ),
        "Destination capability refused: viewing shadow agreement requires the operator"
            .to_string(),
    ] {
        assert_eq!(
            classify_failure(
                "job run-pipeline-worker",
                AuditEventStatus::Failure,
                Some(&wrapped),
            ),
            FailureClass::Denied,
            "a wrapped genuine destination capability refusal remains denied: {wrapped}"
        );
    }
    for quoted in [
        "execution failed: v2 job dispatch: deterministic action `candidate_validate` failed: \
         execution failed: required validation 'make ci-guards' on candidate abc123 \
         (exit 2; failed guards: unit-test-inventory (exit 1): \
         crates/example/destination capability refused.rs:1: error). logs Base verdict: none"
            .to_string(),
        "execution failed: v2 job dispatch: deterministic action `candidate_validate` failed: \
         execution failed: required validation 'make ci-guards' on candidate abc123 \
         (exit 2; failed guards: docs-guard (exit 1): \
         path `crates/destination capability refused.rs`: unexpected failure). \
         logs Base verdict: none"
            .to_string(),
        format!(
            "execution failed: v2 job dispatch: deterministic action `candidate_validate` \
             failed: execution failed: required validation 'make ci-guards' on candidate abc123 \
             (exit 2; failed guards: docs-guard (exit 1): quoted error: {capability_refusal}). \
             logs Base verdict: none"
        ),
        "execution failed: plugin tool 'guard.run' exited with 1: retry after \
         destination capability refused: upstream error"
            .to_string(),
        "execution failed: deterministic action `pr_complete` refused: required validation \
         'make ci-guards' failed: destination capability refused: quoted"
            .to_string(),
        format!("cli subprocess exited with code 1\nstderr tail:\n{capability_refusal}"),
        "destination capability refused while checking shadow agreement".to_string(),
    ] {
        assert_eq!(
            classify_failure(
                "job run-pipeline-worker",
                AuditEventStatus::Failure,
                Some(&quoted),
            ),
            FailureClass::Unexpected,
            "destination capability text in a path, quote, stderr tail, or without colon stays unexpected: {quoted}"
        );
    }

    // [ORB-42892] A source repair whose retained local branch moved holds for an
    // operator decision: `candidate_resume` holds the run, and its audit row keeps
    // only the refusal text. Other `source repair refused:` integrity or authority
    // failures, this reason with extra detail, and a copy quoted after another
    // failure's own prefix stay unexpected.
    let moved = "source repair refused: retained local branch moved";
    let held = format!("deterministic action `candidate_resume` refused: {moved}");
    for message in [
        held.clone(),
        format!("deterministic action candidate_resume refused: {moved}"),
        format!("execution failed: {held}"),
        format!("v2 job dispatch: {held}"),
        format!("execution failed: v2 job dispatch: {held}"),
    ] {
        assert_eq!(
            classify_failure(
                "job run-pipeline-worker",
                AuditEventStatus::Failure,
                Some(&message),
            ),
            FailureClass::Expected,
            "a retained-branch-moved source repair hold is expected: {message}"
        );
    }
    for message in [
        "source repair refused: published branch lease drifted or disappeared".to_string(),
        "execution failed: deterministic action `candidate_resume` refused: \
         source repair refused: published branch lease drifted or disappeared"
            .to_string(),
        format!(
            "execution failed: deterministic action `candidate_resume` refused: {moved}; the lease drifted"
        ),
        format!("execution failed: plugin tool 'guard.run' exited with 1: {held}"),
        format!("cli subprocess exited with code 1\nstderr tail:\n{held}"),
    ] {
        assert_eq!(
            classify_failure(
                "job run-pipeline-worker",
                AuditEventStatus::Failure,
                Some(&message),
            ),
            FailureClass::Unexpected,
            "an unrelated or quoted source repair refusal stays unexpected: {message}"
        );
    }
}

#[test]
fn completion_deadline_holds_are_expected_but_other_evidence_stays_unexpected() {
    // [ORB-34075] The completion deadline ended a prerequisite read, so the run
    // holds (`delivery_completion_budget_expired`). The audit row keeps the
    // refusal text, not the typed code, and the refusal leads with the message
    // the engine renders for `CompletionBudgetExpired`.
    let deadline_hold = "execution failed: deterministic action `pr_complete` refused: \
                         workflow prerequisite evidence is unavailable \
                         (completion deadline expired)";
    assert_eq!(
        classify_failure(
            "job run-pipeline-worker",
            AuditEventStatus::Failure,
            Some(deadline_hold),
        ),
        FailureClass::Expected,
        "a completion-deadline hold is a documented hold even when its audit row has failure status"
    );
    let deadline_after_recovery = format!(
        "{deadline_hold}; original error before recovery: recoverable VCS conflict during \
         'git_rebase': conflicting paths: src/lib.rs"
    );
    assert_eq!(
        classify_failure(
            "job run-pipeline-worker",
            AuditEventStatus::Failure,
            Some(&deadline_after_recovery),
        ),
        FailureClass::Expected,
        "the original error recorded before a completion-deadline hold does not change it"
    );

    for deadline_hold in [
        "deterministic action `pr_complete` refused: workflow prerequisite evidence is unavailable \
         (completion deadline expired); CI retry diagnostic: {\"stage\":\"jobs\",\"kind\":\"evidence_unavailable\"}",
        "execution failed: deterministic action `pr_complete` refused: workflow prerequisite \
         evidence is unavailable (completion deadline expired); CI retry diagnostic: \
         {\"stage\":\"jobs\",\"kind\":\"evidence_unavailable\"}",
    ] {
        assert_eq!(
            classify_failure(
                "job run-pipeline-worker",
                AuditEventStatus::Failure,
                Some(deadline_hold),
            ),
            FailureClass::Expected,
            "a CI retry diagnostic after a completion-deadline hold is expected: {deadline_hold}"
        );
    }

    let arbitrary_deadline_tail = "deterministic action `pr_complete` refused: workflow \
                                  prerequisite evidence is unavailable \
                                  (completion deadline expired); unrelated detail";
    assert_eq!(
        classify_failure(
            "job run-pipeline-worker",
            AuditEventStatus::Failure,
            Some(arbitrary_deadline_tail),
        ),
        FailureClass::Unexpected,
        "an arbitrary tail after the completion-deadline sentence is not an accepted hold"
    );

    let diagnostic_after_other_refusal = "deterministic action `pr_complete` refused: workflow \
                                          prerequisite evidence is unavailable (invalid API JSON); \
                                          CI retry diagnostic: {\"stage\":\"jobs\"}";
    assert_eq!(
        classify_failure(
            "job run-pipeline-worker",
            AuditEventStatus::Failure,
            Some(diagnostic_after_other_refusal),
        ),
        FailureClass::Unexpected,
        "a CI retry diagnostic does not make another prerequisite refusal a deadline hold"
    );

    // Other prerequisite-evidence failures are real evidence failures.
    let invalid_json = "deterministic action `pr_complete` refused: workflow prerequisite \
                        evidence is unavailable (invalid API JSON)";
    assert_eq!(
        classify_failure(
            "job run-pipeline-worker",
            AuditEventStatus::Failure,
            Some(invalid_json),
        ),
        FailureClass::Unexpected,
        "an unreadable prerequisite evidence response is not the completion-deadline hold"
    );

    // The deadline sentence quoted inside another failure's text is not the hold.
    let quoted_sentence = "execution failed: plugin tool 'pilot.refresh' exited with 1: retry \
                           after workflow prerequisite evidence is unavailable (completion \
                           deadline expired): refresh worker failed";
    let quoted_refusal = "execution failed: plugin tool 'pilot.refresh' exited with 1: \
                          deterministic action `pr_complete` refused: workflow prerequisite \
                          evidence is unavailable (completion deadline expired)";
    for quoted in [quoted_sentence, quoted_refusal] {
        assert_eq!(
            classify_failure(
                "job run-pipeline-worker",
                AuditEventStatus::Failure,
                Some(quoted),
            ),
            FailureClass::Unexpected,
            "a deadline sentence quoted inside another failure stays unexpected: {quoted}"
        );
    }

    // Legacy `handoff_land` `failed:` wrapper emitted when `stop_on` converted
    // `CompletionBudgetExpired` into `OrbitError::Execution` before settling.
    let wrapped_tail = "execution failed: handoff_land: execution failed: \
                        workflow prerequisite evidence is unavailable \
                        (completion deadline expired)";
    for action in ["handoff_land", "`handoff_land`"] {
        for prefix in [
            "",
            "execution failed: ",
            "v2 job dispatch: ",
            "execution failed: v2 job dispatch: ",
        ] {
            let message = format!("{prefix}deterministic action {action} failed: {wrapped_tail}");
            assert_eq!(
                classify_failure(
                    "job run-pipeline-worker",
                    AuditEventStatus::Failure,
                    Some(&message),
                ),
                FailureClass::Expected,
                "an anchored handoff_land wrapped completion-deadline failure is expected: {message}"
            );
        }
    }

    let backtick_wrapped = format!("deterministic action `handoff_land` failed: {wrapped_tail}");
    let bare_wrapped = format!("deterministic action handoff_land failed: {wrapped_tail}");
    for rejected in [
        format!("execution failed: plugin tool 'pilot.refresh' exited with 1: {backtick_wrapped}"),
        format!("execution failed: plugin tool 'pilot.refresh' exited with 1: {bare_wrapped}"),
        format!("cli subprocess exited with code 1\nstderr tail:\n{backtick_wrapped}"),
        format!("cli subprocess exited with code 1\nstderr tail:\n{bare_wrapped}"),
        format!("deterministic action `other_action` failed: {wrapped_tail}"),
        format!("deterministic action `candidate_land` failed: {backtick_wrapped}"),
        format!("{backtick_wrapped}; unrelated detail"),
    ] {
        assert_eq!(
            classify_failure(
                "job run-pipeline-worker",
                AuditEventStatus::Failure,
                Some(&rejected),
            ),
            FailureClass::Unexpected,
            "a quoted, stderr-tail, mismatched, or suffixed handoff_land wrapped deadline stays unexpected: {rejected}"
        );
    }
}

#[test]
fn doctor_findings_are_expected_but_a_doctor_crash_stays_unexpected() {
    let findings = format!("{DOCTOR_FINDINGS_MESSAGE_PREFIX}1 failure (review), 3 warnings");
    assert_eq!(
        classify_failure("doctor", AuditEventStatus::Failure, Some(&findings)),
        FailureClass::Expected,
        "a doctor that ran its checks and reported findings is a verdict, not a fault"
    );
    for crash in [
        Some("io error: broken pipe reading config"),
        Some("sqlite: database disk image is malformed"),
        None,
    ] {
        assert_eq!(
            classify_failure("doctor", AuditEventStatus::Failure, crash),
            FailureClass::Unexpected,
            "a doctor that errors before completing its checks must stay unexpected: {crash:?}"
        );
    }
    assert_eq!(
        classify_failure("task show", AuditEventStatus::Failure, Some(&findings)),
        FailureClass::Unexpected,
        "the findings prefix only exempts the doctor surface"
    );
}

#[test]
fn stale_base_refusals_are_expected_but_unrelated_setup_failures_stay_unexpected() {
    let held_diverged = "execution failed: deterministic action worktree_setup refused: \
                         worktree setup refusing stale base: owner checkout '/owner' holds \
                         'agent-main' at a1b2c3, and origin/agent-main is at d4e5f6; the \
                         checkout has diverged from origin, so it was not moved. Left it \
                         untouched for operator inspection. Reconcile the checkout with \
                         origin, then retry.";
    let held_tracked_changes = "execution failed: deterministic action worktree_setup refused: \
                                worktree setup refusing stale base: owner checkout '/owner' \
                                holds 'agent-main' at a1b2c3, and origin/agent-main is at \
                                d4e5f6; the checkout has tracked changes, so the run was not \
                                admitted. Left it untouched for operator inspection. \
                                Reconcile the checkout with origin, then retry.";
    let unattached = "execution failed: deterministic action worktree_setup refused: \
                      worktree setup refusing stale base: no checkout holds 'agent-main', \
                      which is at a1b2c3, and origin/agent-main is at d4e5f6; the branch \
                      has diverged from origin, so it was not moved. Left it untouched for \
                      operator inspection. Reconcile 'agent-main' with origin/agent-main, \
                      then retry.";
    for refusal in [held_diverged, held_tracked_changes, unattached] {
        assert_eq!(
            classify_failure(
                "job run-pipeline-worker",
                AuditEventStatus::Failure,
                Some(refusal),
            ),
            FailureClass::Expected,
            "a stale-base worktree setup refusal is a documented hold even when its audit row has failure status"
        );
    }

    let unrelated_setup_failure = "execution failed: deterministic action worktree_setup failed: \
                                   git fetch origin failed: network unreachable";
    assert_eq!(
        classify_failure(
            "job run-pipeline-worker",
            AuditEventStatus::Failure,
            Some(unrelated_setup_failure),
        ),
        FailureClass::Unexpected,
        "a worktree setup failure without the stale-base marker must stay unexpected"
    );
}

#[test]
fn deferral_rows_and_provider_usage_limits_classify_as_deferred() {
    let limit = "step `implement` failed: [provider_limit] provider=codex \
                 resets_at=2026-10-09T22:42:00Z You've hit your usage limit.";
    for (surface, message) in [
        (
            RUN_DEFERRED_SURFACE,
            Some("ci_failure_sweep deferred current failures"),
        ),
        (RUN_DEFERRED_SURFACE, None),
        ("pipeline.worker.exit", Some(limit)),
        ("run-pipeline-worker", Some(limit)),
    ] {
        assert_eq!(
            classify_failure(surface, AuditEventStatus::Failure, message),
            FailureClass::Deferred,
            "a deferral is listed apart from failures: {surface} {message:?}"
        );
    }
    assert_eq!(
        classify_failure(
            "run-pipeline-worker",
            AuditEventStatus::Failure,
            Some("[provider_capacity] provider=codex cli subprocess exited with code 1"),
        ),
        FailureClass::Unexpected,
        "a provider failure other than a usage limit stays a failure"
    );
}

#[test]
fn task_pilot_refusals_are_expected_by_code_but_prose_mentions_stay_unexpected() {
    // Guards the ORB-30519 repilot refusals (ORB-30781), which the dashboard
    // listed as unexpected signatures. Keyed on the typed code, not the prose.
    // The rendering of `OrbitError::TaskPilotRefused`: `{code}: {message}`.
    let refusals = [
        "task_pilot_already_running: task ORB-30519 is already held by pilot run jrun-20261129-2341-c1; wait for it to finish or cancel it",
        "task_pilot_delivery_running: task ORB-30519 is admitted to delivery run jrun-20261129-2341-c2; wait for it to finish or cancel it",
        "task_pilot_replica_checkout: this checkout is a replica of owner machine dk-server; run the pilot on the owner",
        "task_pilot_unsupported_status: task ORB-30519 has status `review`; only proposed and backlog tasks may be repiloted.",
        "task_pilot_human_crew: task ORB-30519 is assigned to human crew dk-server: operator work the task pilot never assesses; reassign it to an agent crew first",
    ];
    for surface in ["orbit.task.repilot", "task.mutation"] {
        for refusal in refusals {
            assert_eq!(
                classify_failure(surface, AuditEventStatus::Failure, Some(refusal)),
                FailureClass::Expected,
                "a typed task-pilot refusal is a documented guard: {surface} {refusal}"
            );
        }
    }

    for prose in [
        "task pilot could not start for ORB-30519: worker unavailable",
        "execution failed: deterministic action apply_task_pilot_results failed: result file unreadable",
    ] {
        assert_eq!(
            classify_failure("job run-task-pilot", AuditEventStatus::Failure, Some(prose)),
            FailureClass::Unexpected,
            "a task-pilot mention without a refusal code stays unexpected: {prose}"
        );
    }

    // A failure that merely quotes a refusal code, such as a plugin relaying
    // its backend's retry context, is not a refusal.
    for quoted in [
        "execution failed: plugin tool 'pilot.refresh' exited with 1: retry after task_pilot_already_running: refresh worker failed",
        "plugin tool 'pilot.refresh' exited with 1: task_pilot_human_crew: refresh worker failed",
    ] {
        assert_eq!(
            classify_failure("pilot.refresh", AuditEventStatus::Failure, Some(quoted)),
            FailureClass::Unexpected,
            "a quoted refusal code inside another failure stays unexpected: {quoted}"
        );
    }
}

#[test]
fn baseline_red_holds_are_expected_but_a_quoted_marker_stays_unexpected() {
    // The hold a required command leaves when it is red on the candidate and on
    // its pinned base alike (`BaselineRedHold::text`), as the dispatcher wraps it
    // on the `job run-pipeline-worker` audit row.
    let hold_json = concat!(
        r#"{"base_ref":"refs/remotes/origin/agent-main","base_sha":"a1b2c3","#,
        r#""command":"make ci-guards","run_id":"jrun-20261210-1134-c3"}"#,
    );
    let hold = format!(
        "[baseline_red] {hold_json} required validation 'make ci-guards' on candidate d4e5f6 (exit 2)."
    );
    assert_eq!(
        classify_failure(
            "job run-pipeline-worker",
            AuditEventStatus::Failure,
            Some(&hold),
        ),
        FailureClass::Expected,
        "a bare baseline-red hold is a documented hold"
    );

    let dispatched = format!(
        "execution failed: v2 job dispatch: deterministic action `candidate_validate` failed: \
         execution failed: {hold}"
    );
    assert_eq!(
        classify_failure(
            "job run-pipeline-worker",
            AuditEventStatus::Failure,
            Some(&dispatched),
        ),
        FailureClass::Expected,
        "a dispatched baseline-red hold is a documented hold even when its audit row has failure status"
    );

    // The hold's diagnostic tail quotes a denial fragment; the hold still wins.
    let denial_tail = format!(
        "{dispatched} Base verdict: failed identically; guard output: permission denied \
         writing .orbit/tmp/guard.log"
    );
    assert_eq!(
        classify_failure(
            "job run-pipeline-worker",
            AuditEventStatus::Failure,
            Some(&denial_tail),
        ),
        FailureClass::Expected,
        "denial wording in the hold's diagnostic tail does not change a baseline-red hold"
    );

    // A marker quoted inside another failure's text is not the hold.
    for quoted in [
        "execution failed: plugin tool 'guard.run' exited with 1: [baseline_red] retry later",
        "execution failed: deterministic action `pr_complete` failed: forge reported \
         [baseline_red] for pull request #42",
    ] {
        assert_eq!(
            classify_failure(
                "job run-pipeline-worker",
                AuditEventStatus::Failure,
                Some(quoted),
            ),
            FailureClass::Unexpected,
            "a baseline-red marker quoted inside another failure stays unexpected: {quoted}"
        );
    }
}

#[test]
fn source_inspection_fetch_timeout_holds_are_expected_but_quoted_text_stays_unexpected() {
    // [ORB-40576] A bounded full-ancestry fetch that ran past its deadline holds
    // the run (`source_inspection_fetch_timeout`). The audit row keeps the message
    // the typed error renders: `fetch_within` wraps the process timeout as
    // `source inspection: {error}`, and `SourceInspectionFetchTimeout` displays it
    // bare. The command shape follows the recorded excerpt.
    let timeout = "source inspection: process timed out after 120000ms: git -c \
                   core.hooksPath=/dev/null fetch --quiet --no-tags /srv/orbit/repo 0123abcd \
                   in /srv/orbit/repo/.orbit/tmp/inspection";
    assert_eq!(
        classify_failure(
            "job run-pipeline-worker",
            AuditEventStatus::Failure,
            Some(timeout),
        ),
        FailureClass::Expected,
        "a source-inspection fetch timeout is a documented hold even when its audit row has failure status"
    );

    for wrapped in [
        format!("execution failed: {timeout}"),
        format!(
            "execution failed: v2 job dispatch: deterministic action `candidate_validate` \
             failed: execution failed: {timeout}"
        ),
    ] {
        assert_eq!(
            classify_failure(
                "job run-pipeline-worker",
                AuditEventStatus::Failure,
                Some(&wrapped),
            ),
            FailureClass::Expected,
            "a dispatched source-inspection fetch timeout is a documented hold: {wrapped}"
        );
    }

    // The prefix quoted after another failure's own text, a bare process
    // timeout, or a different source-inspection failure stays unexpected.
    for quoted in [
        format!("execution failed: plugin tool 'pilot.refresh' exited with 1: {timeout}"),
        format!(
            "execution failed: deterministic action `candidate_validate` failed: \
             execution failed: required check exited 2; {timeout}"
        ),
        format!("cli subprocess exited with code 1\nstderr tail:\n{timeout}"),
        "process timed out after 120000ms: git fetch --quiet --no-tags /srv/orbit/repo \
         in /srv/orbit/repo"
            .to_string(),
        "source inspection: git -c core.hooksPath=/dev/null fetch --quiet --no-tags \
         /srv/orbit/repo failed: fatal: unable to access the remote"
            .to_string(),
    ] {
        assert_eq!(
            classify_failure(
                "job run-pipeline-worker",
                AuditEventStatus::Failure,
                Some(&quoted),
            ),
            FailureClass::Unexpected,
            "a quoted or non-timeout source-inspection failure stays unexpected: {quoted}"
        );
    }
}

#[test]
fn decision_lookup_misses_are_expected_but_quoted_codes_stay_unexpected() {
    // A documented decision-lookup miss renders as `{code}: {message}`.
    let request_not_found = "request_not_found: no decision request `req-abc` in this \
                             workspace; see `orbit decision list --all` or `orbit.decision` \
                             with action `list` and `include_closed: true` for valid \
                             request IDs";
    for surface in ["orbit.decision.show", "orbit.decision"] {
        assert_eq!(
            classify_failure(surface, AuditEventStatus::Failure, Some(request_not_found)),
            FailureClass::Expected,
            "a documented decision-lookup miss is expected: {surface} {request_not_found}"
        );
    }

    // The refusal still leads when the dispatcher wraps the action's error.
    let dispatched = format!(
        "execution failed: v2 job dispatch: deterministic action `decision_show` failed: \
         execution failed: {request_not_found}"
    );
    assert_eq!(
        classify_failure(
            "orbit.decision.show",
            AuditEventStatus::Failure,
            Some(&dispatched),
        ),
        FailureClass::Expected,
        "a dispatched decision-lookup miss is a documented miss even when its audit row has failure status"
    );

    // An unrelated failure without a lookup-miss code stays unexpected.
    assert_eq!(
        classify_failure(
            "orbit.decision.show",
            AuditEventStatus::Failure,
            Some("database unavailable"),
        ),
        FailureClass::Unexpected,
        "a decision lookup failure without the refusal code must stay unexpected"
    );

    // A failure that merely quotes a lookup-miss code inside another
    // failure's text is not the miss.
    let quoted = "execution failed: plugin tool 'locks.refresh' exited with 1: retry after \
                  request_not_found: refresh worker failed";
    assert_eq!(
        classify_failure(
            "orbit.decision.show",
            AuditEventStatus::Failure,
            Some(quoted)
        ),
        FailureClass::Unexpected,
        "a quoted lookup-miss code inside another failure stays unexpected: {quoted}"
    );

    // A lookup-miss code quoted only in a generic CLI stderr tail is not the
    // miss: classification sees the failure text before the tail.
    let stderr_tail =
        format!("cli subprocess exited with code 1\nstderr tail:\n{request_not_found}");
    assert_eq!(
        classify_failure(
            "orbit.decision.show",
            AuditEventStatus::Failure,
            Some(&stderr_tail),
        ),
        FailureClass::Unexpected,
        "a lookup-miss code quoted in a CLI stderr tail stays unexpected"
    );
}

#[test]
fn draft_pr_holds_are_expected_but_unrecognized_pr_complete_failures_stay_unexpected() {
    // [ORB-38649] A draft-PR hold parks the run (`delivery_pr_draft`); the
    // audit row keeps the refusal text, not the typed code.
    let draft_hold = "execution failed: deterministic action `pr_complete` refused: \
                      pr_complete: pull request #42 cannot be merged (the pull request is \
                      still a draft); branch protection or required reviews are unsatisfied \
                      and this run does not bypass them — the task stays in review.";
    assert_eq!(
        classify_failure(
            "job run-pipeline-worker",
            AuditEventStatus::Failure,
            Some(draft_hold),
        ),
        FailureClass::Expected,
        "a draft-PR hold is a documented hold even when its audit row has failure status"
    );

    let unrecognized_hold_shape = "execution failed: deterministic action `pr_complete` refused: \
                                   pr_complete: pull request #42 cannot be merged (transient \
                                   forge error); the task stays in review";
    assert_eq!(
        classify_failure(
            "job run-pipeline-worker",
            AuditEventStatus::Failure,
            Some(unrecognized_hold_shape),
        ),
        FailureClass::Unexpected,
        "a pr_complete refusal without a documented hold shape must stay unexpected"
    );

    // The draft fragment without the hold's `the task stays in review`
    // marker is not the hold.
    let draft_without_hold_marker = "execution failed: deterministic action `pr_complete` refused: \
                                     pr_complete: pull request #42 cannot be merged (the pull \
                                     request is still a draft); retry landing once ready";
    assert_eq!(
        classify_failure(
            "job run-pipeline-worker",
            AuditEventStatus::Failure,
            Some(draft_without_hold_marker),
        ),
        FailureClass::Unexpected,
        "a draft fragment without the stays-in-review marker stays unexpected"
    );

    // A draft mention quoted outside the `pr_complete` refusal prefix is not
    // the hold, even when it names the same draft state.
    for quoted in [
        "execution failed: plugin tool 'merge.run' exited with 1: pull request #42 cannot \
         be merged (the pull request is still a draft); retry later",
        "execution failed: deterministic action `pr_complete` failed: database unavailable \
         (the pull request is still a draft)",
    ] {
        assert_eq!(
            classify_failure(
                "job run-pipeline-worker",
                AuditEventStatus::Failure,
                Some(quoted),
            ),
            FailureClass::Unexpected,
            "a draft mention outside the pr_complete refusal prefix stays unexpected: {quoted}"
        );
    }
}

#[test]
fn notice_invalid_field_refusals_are_expected_but_quoted_codes_stay_unexpected() {
    // A documented notice-validation refusal renders as `{code}: {message}`.
    let invalid_field = "notice_invalid_field: `reason` is 1 to 240 characters of single-line text";
    for surface in ["orbit.notice.close", "orbit.notice.post"] {
        assert_eq!(
            classify_failure(surface, AuditEventStatus::Failure, Some(invalid_field)),
            FailureClass::Expected,
            "a documented notice-validation refusal is expected: {surface} {invalid_field}"
        );
    }

    // The refusal still leads when the dispatcher wraps the action's error.
    for wrapped in [
        format!("execution failed: {invalid_field}"),
        format!(
            "execution failed: v2 job dispatch: deterministic action `notice_close` \
             failed: execution failed: {invalid_field}"
        ),
    ] {
        assert_eq!(
            classify_failure(
                "orbit.notice.close",
                AuditEventStatus::Failure,
                Some(&wrapped),
            ),
            FailureClass::Expected,
            "a dispatched notice-validation refusal is expected even when its audit row has failure status: {wrapped}"
        );
    }

    // A failure that merely quotes the code inside another failure's text is
    // not the refusal.
    let quoted = "execution failed: plugin tool 'locks.refresh' exited with 1: retry after \
                  notice_invalid_field: `reason` is 1 to 240 characters of single-line \
                  text; refresh worker failed";
    assert_eq!(
        classify_failure(
            "orbit.notice.close",
            AuditEventStatus::Failure,
            Some(quoted)
        ),
        FailureClass::Unexpected,
        "a quoted notice-validation code inside another failure stays unexpected: {quoted}"
    );

    // A code quoted only in a generic CLI stderr tail is not the refusal:
    // classification sees the failure text before the tail.
    let stderr_tail = format!("cli subprocess exited with code 1\nstderr tail:\n{invalid_field}");
    assert_eq!(
        classify_failure(
            "orbit.notice.close",
            AuditEventStatus::Failure,
            Some(&stderr_tail),
        ),
        FailureClass::Unexpected,
        "a notice-validation code quoted in a CLI stderr tail stays unexpected"
    );
}

#[test]
fn notice_not_found_refusals_are_expected_but_quoted_codes_stay_unexpected() {
    // A documented notice-lookup miss renders as `{code}: {message}`
    // (`NoticeRefusalCode::NotFound`).
    let notice_not_found = "notice_not_found: no such notice 'ntc_missing'; \
                            see `orbit notice list --status all` for valid notice IDs";
    for surface in ["orbit.notice.show", "orbit.notice.close"] {
        assert_eq!(
            classify_failure(surface, AuditEventStatus::Failure, Some(notice_not_found)),
            FailureClass::Expected,
            "a documented notice-lookup miss is expected: {surface} {notice_not_found}"
        );
    }

    // The refusal still leads when the dispatcher wraps the action's error, or
    // with mixed casing.
    for wrapped in [
        format!("execution failed: {notice_not_found}"),
        format!("v2 job dispatch: {notice_not_found}"),
        format!(
            "execution failed: v2 job dispatch: deterministic action `notice_show` \
             failed: execution failed: {notice_not_found}"
        ),
        "Notice_not_found: no such notice 'ntc_missing'".to_string(),
    ] {
        assert_eq!(
            classify_failure(
                "orbit.notice.show",
                AuditEventStatus::Failure,
                Some(&wrapped),
            ),
            FailureClass::Expected,
            "a dispatched notice-lookup miss is expected even when its audit row has failure status: {wrapped}"
        );
    }

    // A failure that merely quotes the code inside another failure's text, or
    // lacks the colon separator, stays unexpected.
    for quoted in [
        format!(
            "execution failed: plugin tool 'locks.refresh' exited with 1: \
             retry after {notice_not_found}; refresh worker failed"
        ),
        format!("cli subprocess exited with code 1\nstderr tail:\n{notice_not_found}"),
        "notice_not_found without colon separator".to_string(),
        "database unavailable".to_string(),
    ] {
        assert_eq!(
            classify_failure(
                "orbit.notice.show",
                AuditEventStatus::Failure,
                Some(&quoted),
            ),
            FailureClass::Unexpected,
            "a quoted, stderr-tail, missing-colon, or unrelated failure stays unexpected: {quoted}"
        );
    }
}

#[test]
fn superseded_decision_requests_are_expected_but_quoted_codes_stay_unexpected() {
    // A decision request that was already answered or superseded renders as
    // `{code}: {message}` (`DecisionRefusalCode::RequestSuperseded`).
    let superseded = "request_superseded: decision request `dr-abc` was already answered by \
                      human; nothing was applied";
    for surface in ["task.mutation", "orbit.decision"] {
        assert_eq!(
            classify_failure(surface, AuditEventStatus::Failure, Some(superseded)),
            FailureClass::Expected,
            "a superseded decision answer is a documented refusal: {surface} {superseded}"
        );
    }

    // The refusal still leads when the dispatcher wraps the action's error.
    let dispatched = format!(
        "execution failed: v2 job dispatch: deterministic action `decision_answer` failed: \
         execution failed: {superseded}"
    );
    assert_eq!(
        classify_failure(
            "task.mutation",
            AuditEventStatus::Failure,
            Some(&dispatched),
        ),
        FailureClass::Expected,
        "a dispatched superseded-answer refusal is expected even when its audit row has failure status"
    );

    // A failure that merely quotes the code inside another failure's text is
    // not the refusal.
    let quoted = "execution failed: plugin tool 'locks.refresh' exited with 1: retry after \
                  request_superseded: decision request `dr-abc` was already answered by human; \
                  refresh worker failed";
    assert_eq!(
        classify_failure("task.mutation", AuditEventStatus::Failure, Some(quoted)),
        FailureClass::Unexpected,
        "a quoted superseded code inside another failure stays unexpected: {quoted}"
    );

    // A code quoted only in a generic CLI stderr tail is not the refusal:
    // classification sees the failure text before the tail.
    let stderr_tail = format!("cli subprocess exited with code 1\nstderr tail:\n{superseded}");
    assert_eq!(
        classify_failure(
            "task.mutation",
            AuditEventStatus::Failure,
            Some(&stderr_tail),
        ),
        FailureClass::Unexpected,
        "a superseded code quoted in a CLI stderr tail stays unexpected"
    );
}

#[test]
fn handoff_land_requeues_are_expected_but_quoted_outcomes_stay_unexpected() {
    // [ORB-39661] `handoff_land` refuses a pull request whose status check
    // failed, classifies the failure as the candidate's own, and ends the
    // claim so the task requeues for repair; the audit row keeps the refusal
    // text (`handoff_land: pull request #<N> cannot be merged (...)`), not a
    // typed code.
    let candidate_outcome = "the owner ends the claim and returns the task to the backlog, \
                             where its next run repairs this candidate";
    let requeue_outcome = "the automatic repair is already spent, so the owner ends the claim \
                           and returns the task to the backlog, where its next run repairs \
                           this candidate";
    for outcome in [candidate_outcome, requeue_outcome] {
        for refusal in [
            format!(
                "execution failed: deterministic action `handoff_land` refused: \
                 handoff_land: pull request #15521 cannot be merged (status check \
                 'Check / Clippy / Test' failed); classified `candidate`: failed checks \
                 on head abc123; {outcome}"
            ),
            format!(
                "execution failed: deterministic action handoff_land refused: \
                 handoff_land: pull request #42 cannot be merged (status check 'Test' \
                 failed); classified `candidate`: one failed check; {outcome}"
            ),
        ] {
            assert_eq!(
                classify_failure(
                    "job run-pipeline-worker",
                    AuditEventStatus::Failure,
                    Some(&refusal),
                ),
                FailureClass::Expected,
                "a handoff_land candidate-requeue outcome is a documented hold: {refusal}"
            );
        }
    }

    // An unclassified `handoff_land` refusal stays unexpected.
    let unclassified = "execution failed: deterministic action `handoff_land` refused: \
                        handoff_land: pull request #42 cannot be merged (status check 'Test' \
                        failed); the failure was not classified (job text unreadable), so the \
                        candidate stays in review";
    assert_eq!(
        classify_failure(
            "job run-pipeline-worker",
            AuditEventStatus::Failure,
            Some(unclassified),
        ),
        FailureClass::Unexpected,
        "an unclassified handoff_land refusal must stay unexpected"
    );

    // A status-check refusal without the candidate/requeue outcome is not
    // the requeue hold.
    let without_outcome = "execution failed: deterministic action `handoff_land` refused: \
                           handoff_land: pull request #42 cannot be merged (status check \
                           'Test' failed); classified `candidate`: one failed check; retry \
                           landing";
    assert_eq!(
        classify_failure(
            "job run-pipeline-worker",
            AuditEventStatus::Failure,
            Some(without_outcome),
        ),
        FailureClass::Unexpected,
        "a handoff_land refusal without the candidate/requeue outcome stays unexpected"
    );

    // A non-status-check merge refusal carrying the outcome is not the
    // check-failure requeue.
    let non_check = format!(
        "execution failed: deterministic action `handoff_land` refused: \
         handoff_land: pull request #42 cannot be merged (the pull request is still a \
         draft); classified `candidate`: no counterparty; {candidate_outcome}"
    );
    assert_eq!(
        classify_failure(
            "job run-pipeline-worker",
            AuditEventStatus::Failure,
            Some(&non_check),
        ),
        FailureClass::Unexpected,
        "a non-status-check handoff_land refusal stays unexpected"
    );

    // A forge/transport fault whose cause quotes the outcome is still a
    // forge fault: the refusal reason does not lead with the pull-request
    // merge refusal.
    let forge_gap_quoting_outcome = format!(
        "execution failed: deterministic action `handoff_land` refused: \
         delivery_forge_observation_unavailable: completion could not read the forge \
         (private automation VCS pr.status failed: TLS handshake timeout); \
         {candidate_outcome}"
    );
    assert_eq!(
        classify_failure(
            "job run-pipeline-worker",
            AuditEventStatus::Failure,
            Some(&forge_gap_quoting_outcome),
        ),
        FailureClass::Unexpected,
        "a forge fault quoting the candidate outcome stays unexpected"
    );

    // The outcome quoted inside another failure's text is not the hold, and
    // a `handoff_land` failure (not a refusal) never matches.
    for quoted in [
        format!(
            "execution failed: plugin tool 'landing.refresh' exited with 1: retry after \
             handoff_land: pull request #42 cannot be merged (status check 'Test' \
             failed); classified `candidate`: one failed check; {candidate_outcome}"
        ),
        format!(
            "execution failed: deterministic action `handoff_land` failed: \
             handoff_land: pull request #42 cannot be merged (status check 'Test' \
             failed); classified `candidate`: one failed check; {candidate_outcome}"
        ),
    ] {
        assert_eq!(
            classify_failure(
                "job run-pipeline-worker",
                AuditEventStatus::Failure,
                Some(&quoted),
            ),
            FailureClass::Unexpected,
            "a quoted outcome or a failed (not refused) handoff_land stays unexpected: {quoted}"
        );
    }

    // [ORB-39800] A complete prior `handoff_land` refusal quoted after
    // another failure's own prefix is not this row's refusal: a plugin tool
    // replaying captured landing output names its own failure first, so the
    // quoted wrapper does not lead the failure text.
    for quoted in [
        format!(
            "execution failed: plugin tool 'landing.refresh' exited with 1: \
             execution failed: deterministic action `handoff_land` refused: \
             handoff_land: pull request #42 cannot be merged (status check 'Test' \
             failed); classified `candidate`: one failed check; {candidate_outcome}"
        ),
        format!(
            "execution failed: plugin tool 'landing.refresh' exited with 1: \
             deterministic action `handoff_land` refused: \
             handoff_land: pull request #15521 cannot be merged (status check \
             'Check / Clippy / Test' failed); classified `candidate`: failed checks \
             on head abc123; {requeue_outcome}"
        ),
        format!(
            "execution failed: deterministic action `candidate_land` failed: \
             execution failed: plugin tool 'landing.refresh' exited with 1: \
             deterministic action handoff_land refused: \
             handoff_land: pull request #42 cannot be merged (status check 'Test' \
             failed); classified `candidate`: one failed check; {candidate_outcome}"
        ),
    ] {
        assert_eq!(
            classify_failure(
                "job run-pipeline-worker",
                AuditEventStatus::Failure,
                Some(&quoted),
            ),
            FailureClass::Unexpected,
            "a complete handoff_land refusal quoted after another failure stays unexpected: {quoted}"
        );
    }

    // [ORB-39801] When an owed hosted check fails before branch protection
    // refuses the merge, `handoff_land` renders `pull request #<N>: hosted check
    // '<name>' (failed|reports an unreadable state); the review owed it to that
    // check` and still routes a candidate failure through `StopForRequeue`.
    for outcome in [candidate_outcome, requeue_outcome] {
        for status_wording in ["failed", "reports an unreadable state"] {
            for refusal in [
                format!(
                    "execution failed: deterministic action `handoff_land` refused: \
                     handoff_land: pull request #15521: hosted check 'Check / Clippy / Test' \
                     {status_wording}; the review owed it to that check; classified `candidate`: \
                     failed checks on head abc123; {outcome}"
                ),
                format!(
                    "execution failed: deterministic action handoff_land refused: \
                     handoff_land: pull request #42: hosted check 'Test' {status_wording}; \
                     the review owed it to that check; classified `candidate`: one failed check; \
                     {outcome}"
                ),
            ] {
                assert_eq!(
                    classify_failure(
                        "job run-pipeline-worker",
                        AuditEventStatus::Failure,
                        Some(&refusal),
                    ),
                    FailureClass::Expected,
                    "an owed hosted-check requeue is a documented hold: {refusal}"
                );
            }
        }
    }

    // Denial wording inside a log excerpt does not override a recorded requeue.
    let requeue_with_denial_log = format!(
        "execution failed: deterministic action `handoff_land` refused: \
         handoff_land: pull request #42: hosted check 'Test' failed; the review owed it to \
         that check; classified `candidate`: 'Test' (candidate: failed, run Some(1), job 2) \
         failed with signature `sig`; log excerpt:\nPermission denied while fetching artifact; \
         {candidate_outcome}"
    );
    assert_eq!(
        classify_failure(
            "job run-pipeline-worker",
            AuditEventStatus::Failure,
            Some(&requeue_with_denial_log),
        ),
        FailureClass::Expected,
        "denial wording in a failed owed check's log excerpt does not change a requeue hold"
    );

    // Truncated refusal reasons preserve both the owed-check prefix and the
    // trailing requeue outcome.
    let truncated_requeue = format!(
        "execution failed: deterministic action `handoff_land` refused: \
         handoff_land: pull request #42: hosted check 'Test' failed; the review owed it to \
         that check; classified `candidate`: {}\n[… truncated …]\n{}; {requeue_outcome}",
        "x".repeat(2900),
        "y".repeat(800),
    );
    assert_eq!(
        classify_failure(
            "job run-pipeline-worker",
            AuditEventStatus::Failure,
            Some(&truncated_requeue),
        ),
        FailureClass::Expected,
        "a truncated owed hosted-check requeue keeping prefix and outcome stays expected"
    );

    // Non-requeue owed hosted-check failures keep their existing classifications.
    for unexpected in [
        "execution failed: deterministic action `handoff_land` refused: \
         handoff_land: pull request #42: hosted check 'Test' failed; the review owed it to \
         that check, so the candidate stays in review",
        "execution failed: deterministic action `handoff_land` refused: \
         handoff_land: pull request #42: hosted check 'Test' reports an unreadable state; \
         the review owed it to that check, so the candidate stays in review",
        "execution failed: deterministic action `handoff_land` refused: \
         handoff_land: pull request #42: hosted check 'Test' failed; the review owed it to \
         that check; the failure was not classified (job text unreadable), so the candidate \
         stays in review",
        "execution failed: deterministic action `handoff_land` refused: \
         handoff_land: pull request #42: hosted check 'Test' failed; the review owed it to \
         that check; classified `flaky`: one failed check; the candidate is handed to one \
         automatic repair",
        "execution failed: deterministic action `handoff_land` refused: \
         handoff_land: pull request #42: hosted check 'Test' failed; the review owed it to \
         that check; classified `base_suspect`: one failed check; waiting for a same-signature \
         pull_request rerun and a successful same-check agent-main run on the accepted base \
         ancestry; no candidate repair",
        // A log excerpt quoting the requeue outcome inside a non-requeue stop
        // must not turn that stop into an Expected requeue.
        "execution failed: deterministic action `handoff_land` refused: \
         handoff_land: pull request #42: hosted check 'Test' failed; the review owed it to \
         that check; classified `candidate`: log excerpt:\n\
         the owner ends the claim and returns the task to the backlog, where its next run \
         repairs this candidate; the candidate stays in review",
        "execution failed: deterministic action `handoff_land` refused: \
         handoff_land: pull request #42: hosted check 'Test' failed; the review owed it to \
         that check; classified `candidate`: log excerpt:\n\
         the automatic repair is already spent, so the owner ends the claim and returns the \
         task to the backlog, where its next run repairs this candidate; retry landing",
    ] {
        assert_eq!(
            classify_failure(
                "job run-pipeline-worker",
                AuditEventStatus::Failure,
                Some(unexpected),
            ),
            FailureClass::Unexpected,
            "a non-requeue owed hosted-check failure stays unexpected: {unexpected}"
        );
    }

    let denied_non_requeue = "execution failed: deterministic action `handoff_land` refused: \
                              handoff_land: pull request #42: hosted check 'Test' failed; the \
                              review owed it to that check; the failure was not classified \
                              (permission denied), so the candidate stays in review";
    assert_eq!(
        classify_failure(
            "job run-pipeline-worker",
            AuditEventStatus::Failure,
            Some(denied_non_requeue),
        ),
        FailureClass::Denied,
        "a non-requeue owed hosted-check failure keeps its Denied classification"
    );

    let fallback_expected_non_requeue = "execution failed: deterministic action `handoff_land` \
                                         refused: handoff_land: pull request #42: hosted check \
                                         'Test' failed; the review owed it to that check; the \
                                         failure was not classified (not found), so the candidate \
                                         stays in review";
    assert_eq!(
        classify_failure(
            "job run-pipeline-worker",
            AuditEventStatus::Failure,
            Some(fallback_expected_non_requeue),
        ),
        FailureClass::Expected,
        "a non-requeue owed hosted-check failure keeps its fallback Expected classification"
    );

    // Malformed, non-anchored, or non-refusal quotes stay unexpected.
    for quoted in [
        format!(
            "execution failed: plugin tool 'landing.refresh' exited with 1: \
             execution failed: deterministic action `handoff_land` refused: \
             handoff_land: pull request #42: hosted check 'Test' failed; the review owed it to \
             that check; classified `candidate`: one failed check; {candidate_outcome}"
        ),
        format!(
            "execution failed: deterministic action `handoff_land` failed: \
             handoff_land: pull request #42: hosted check 'Test' failed; the review owed it to \
             that check; classified `candidate`: one failed check; {requeue_outcome}"
        ),
        format!(
            "execution failed: deterministic action `handoff_land` refused: \
             handoff_land: pull request #abc: hosted check 'Test' failed; the review owed it to \
             that check; classified `candidate`: one failed check; {candidate_outcome}"
        ),
        format!(
            "execution failed: deterministic action `handoff_land` refused: \
             delivery_forge_observation_unavailable: completion could not read the forge \
             (pull request #42: hosted check 'Test' failed; the review owed it to that check); \
             {candidate_outcome}"
        ),
    ] {
        assert_eq!(
            classify_failure(
                "job run-pipeline-worker",
                AuditEventStatus::Failure,
                Some(&quoted),
            ),
            FailureClass::Unexpected,
            "a quoted, malformed, or failed owed hosted-check message stays unexpected: {quoted}"
        );
    }

    // [ORB-39884] A primary `review_gate_settle` reject/incomplete verdict is
    // a documented delivery outcome: the refusal wrapper leads the failure
    // text past the dispatch wrappers.
    for primary in [
        "deterministic action review_gate_settle refused: review_gate_blocked: verdict \
         reject (findings); 1 finding(s) recorded",
        "execution failed: deterministic action `review_gate_settle` refused: \
         review_gate_blocked: verdict incomplete (missing evidence)",
        "execution failed: v2 job dispatch: deterministic action `review_gate_settle` \
         failed: execution failed: deterministic action `review_gate_settle` refused: \
         review_gate_blocked: verdict reject (findings)",
    ] {
        assert_eq!(
            classify_failure(
                "job run-pipeline-worker",
                AuditEventStatus::Failure,
                Some(primary),
            ),
            FailureClass::Expected,
            "a primary review-gate verdict stays expected: {primary}"
        );
    }

    // A primary non-verdict review refusal is not a verdict outcome.
    for primary in [
        "execution failed: deterministic action `review_gate_settle` refused: \
         review_abandoned: reviewer exited with only its placeholder report",
        "execution failed: deterministic action `review_gate_settle` refused: \
         review_gate_blocked: verdict rejected_by_executor",
    ] {
        assert_eq!(
            classify_failure(
                "job run-pipeline-worker",
                AuditEventStatus::Failure,
                Some(primary),
            ),
            FailureClass::Unexpected,
            "a primary non-verdict review refusal stays unexpected: {primary}"
        );
    }

    // A quoted review-gate verdict inside an otherwise unexpected failure
    // does not make that failure a verdict outcome.
    for quoted in [
        "execution failed: plugin tool 'pilot.refresh' exited with 1: \
         execution failed: deterministic action `review_gate_settle` refused: \
         review_gate_blocked: verdict reject (findings)",
        "execution failed: plugin tool 'pilot.refresh' exited with 1: \
         deterministic action review_gate_settle refused: \
         review_gate_blocked: verdict incomplete (missing evidence)",
        "execution failed: deterministic action `candidate_validate` failed: \
         execution failed: required check exited 2; earlier step recorded \
         deterministic action `review_gate_settle` refused: \
         review_gate_blocked: verdict reject (findings)",
    ] {
        assert_eq!(
            classify_failure(
                "job run-pipeline-worker",
                AuditEventStatus::Failure,
                Some(quoted),
            ),
            FailureClass::Unexpected,
            "a quoted review-gate verdict stays unexpected: {quoted}"
        );
    }

    // A recorded landing requeue stays expected when the failed job's log
    // excerpt quotes a review-gate refusal, verdict or not, for both the
    // candidate and already-spent repair outcomes.
    let quoted_refusals = [
        "deterministic action `review_gate_settle` refused: review_abandoned: \
         reviewer exited with only its placeholder report",
        "deterministic action review_gate_settle refused: review_gate_blocked: verdict \
         reject (findings)",
        "deterministic action `review_gate_settle` refused: review_gate_blocked: verdict \
         incomplete (missing evidence)",
    ];
    for outcome in [candidate_outcome, requeue_outcome] {
        for quote in quoted_refusals {
            for refusal in [
                format!(
                    "execution failed: deterministic action `handoff_land` refused: \
                     handoff_land: pull request #42 cannot be merged (status check 'Test' \
                     failed); classified `candidate`: 'Test' (candidate: failed, run Some(1), \
                     job 2) failed with signature `sig`; log excerpt:\n{quote}; {outcome}"
                ),
                format!(
                    "execution failed: deterministic action `handoff_land` refused: \
                     handoff_land: pull request #42: hosted check 'Test' failed; the review \
                     owed it to that check; classified `candidate`: 'Test' \
                     (candidate: failed, run Some(1), job 2) failed with signature `sig`; \
                     log excerpt:\n{quote}; {outcome}"
                ),
            ] {
                assert_eq!(
                    classify_failure(
                        "job run-pipeline-worker",
                        AuditEventStatus::Failure,
                        Some(&refusal),
                    ),
                    FailureClass::Expected,
                    "a landing requeue quoting a review refusal stays expected: {refusal}"
                );
            }
        }
    }

    // A quoted verdict inside a non-requeue landing stop does not turn that
    // stop into an expected outcome.
    for refusal in [
        "execution failed: deterministic action `handoff_land` refused: \
         handoff_land: pull request #42: hosted check 'Test' failed; the review owed it to \
         that check; classified `candidate`: log excerpt:\n\
         deterministic action `review_gate_settle` refused: \
         review_gate_blocked: verdict reject (findings); the candidate stays in review",
        "execution failed: deterministic action `handoff_land` refused: \
         handoff_land: pull request #42 cannot be merged (status check 'Test' failed); \
         classified `candidate`: log excerpt:\n\
         deterministic action review_gate_settle refused: \
         review_gate_blocked: verdict incomplete (missing evidence); retry landing",
    ] {
        assert_eq!(
            classify_failure(
                "job run-pipeline-worker",
                AuditEventStatus::Failure,
                Some(refusal),
            ),
            FailureClass::Unexpected,
            "a non-requeue landing stop quoting a verdict stays unexpected: {refusal}"
        );
    }
}

#[test]
fn completion_held_handoff_landings_are_expected_but_quoted_or_suffixless_text_stays_unexpected() {
    // [ORB-41750] A completion.hold rule stopped the owner landing
    // (`delivery_completion_held`): the audit row keeps the anchored
    // `handoff_land` refusal text, not the typed code. The original
    // rendering carries the full hold summary plus the owner-landing hold
    // suffix, for both paths-rule and tags-rule matches.
    let tags_hold = "handoff_land: held for review: tags security-review matched \
                     security-review (bundled task ORB-1) (rule security-tag); the owner's \
                     landing stopped before merging anything, so the candidate stays in \
                     review for a person";
    let paths_hold = "handoff_land: held for review: paths src/** matched src/feature.txt \
                      (rule protected-feature); the owner's landing stopped before merging \
                      anything, so the candidate stays in review for a person";
    for hold in [tags_hold, paths_hold] {
        for refusal in [
            format!("deterministic action `handoff_land` refused: {hold}"),
            format!("deterministic action handoff_land refused: {hold}"),
            format!("execution failed: deterministic action `handoff_land` refused: {hold}"),
            format!("execution failed: deterministic action handoff_land refused: {hold}"),
            format!(
                "execution failed: v2 job dispatch: deterministic action `handoff_land` \
                 failed: execution failed: deterministic action `handoff_land` refused: {hold}"
            ),
        ] {
            assert_eq!(
                classify_failure(
                    "job run-pipeline-worker",
                    AuditEventStatus::Failure,
                    Some(&refusal),
                ),
                FailureClass::Expected,
                "a completion-held handoff_land refusal is a documented hold: {refusal}"
            );
        }
    }

    // ORB-41828 shortened the reason production renders now; the shortened
    // complete rendering, naming its rule, is the same hold.
    let shortened_hold = concat!(
        "handoff_land: the owner's landing stopped before merging, held for review ",
        "by rule protected-feature",
    );
    for refusal in [
        format!("deterministic action `handoff_land` refused: {shortened_hold}"),
        format!("deterministic action handoff_land refused: {shortened_hold}"),
        format!("execution failed: deterministic action `handoff_land` refused: {shortened_hold}"),
    ] {
        assert_eq!(
            classify_failure(
                "job run-pipeline-worker",
                AuditEventStatus::Failure,
                Some(&refusal),
            ),
            FailureClass::Expected,
            "a shortened completion-held handoff_land refusal is a documented hold: {refusal}"
        );
    }

    // The held-for-review text without the owner-landing hold suffix is not
    // the completion hold, even behind the anchored refusal wrapper.
    for suffixless in [
        "execution failed: deterministic action `handoff_land` refused: \
         handoff_land: held for review: tags security-review matched security-review \
         (rule security-tag)",
        "execution failed: deterministic action `handoff_land` refused: \
         handoff_land: held for review: tags security-review matched security-review \
         (rule security-tag); retry landing",
        "execution failed: deterministic action `handoff_land` refused: \
         handoff_land: the owner's landing stopped before merging, held for review by rule ",
        "execution failed: deterministic action `handoff_land` refused: \
         handoff_land: held for review: ; the owner's landing stopped before merging \
         anything, so the candidate stays in review for a person",
    ] {
        assert_eq!(
            classify_failure(
                "job run-pipeline-worker",
                AuditEventStatus::Failure,
                Some(suffixless),
            ),
            FailureClass::Unexpected,
            "a suffixless completion-hold mention stays unexpected: {suffixless}"
        );
    }

    // A complete refusal quoted after another failure's own prefix, or only
    // in a generic CLI stderr tail, is not this row's refusal.
    for quoted in [
        format!(
            "execution failed: plugin tool 'landing.refresh' exited with 1: \
             deterministic action `handoff_land` refused: {tags_hold}"
        ),
        format!(
            "execution failed: plugin tool 'landing.refresh' exited with 1: \
             execution failed: deterministic action `handoff_land` refused: {tags_hold}"
        ),
        format!(
            "execution failed: plugin tool 'landing.refresh' exited with 1: \
             deterministic action `handoff_land` refused: {shortened_hold}"
        ),
        format!(
            "cli subprocess exited with code 1\nstderr tail:\n\
             execution failed: deterministic action `handoff_land` refused: {tags_hold}"
        ),
        format!("cli subprocess exited with code 1\nstderr tail:\n{tags_hold}"),
    ] {
        assert_eq!(
            classify_failure(
                "job run-pipeline-worker",
                AuditEventStatus::Failure,
                Some(&quoted),
            ),
            FailureClass::Unexpected,
            "a quoted completion-hold refusal stays unexpected: {quoted}"
        );
    }
}

#[test]
fn inapplicable_answers_are_expected_but_landing_faults_and_quoted_codes_stay_unexpected() {
    let refusals = [
        "answer_not_applicable: Cannot approve this pilot warning (the reviewed assessment \
         changed). Fix the blocker or re-pilot.",
        "answer_not_applicable: task-pilot holds this proposal (duplicate) and an approval does \
         not resolve that hold; nothing was applied, the task stays proposed and the request \
         stays open",
        "answer_not_applicable: option `1` cannot be applied (the task is done, not blocked); \
         nothing was applied and the request stays open",
    ];
    for refusal in refusals {
        for message in [
            refusal.to_string(),
            format!("execution failed: {refusal}"),
            format!(
                "execution failed: v2 job dispatch: deterministic action `answer_decision` \
                 failed: execution failed: {refusal}"
            ),
        ] {
            for surface in ["orbit.task.block_triage", "task.mutation"] {
                assert_eq!(
                    classify_failure(surface, AuditEventStatus::Failure, Some(&message)),
                    FailureClass::Expected,
                    "an inapplicable answer is a documented refusal: {surface} {message}"
                );
            }
        }
    }

    // The landing message also wraps real faults, including ones whose text
    // carries an expected or denial marker.
    for cause in [
        "execution failed: gh pr view: connection reset by peer",
        "execution failed: gh pr merge: Resource not found",
        "execution failed: gh pr merge: permission denied",
        "store error: database is locked",
        "Pull Request is not mergeable",
    ] {
        let refusal = format!(
            "answer_not_applicable: the handoff cannot land ({cause}); nothing was applied and \
             the request stays open"
        );
        for message in [refusal.clone(), format!("execution failed: {refusal}")] {
            assert_eq!(
                classify_failure(
                    "orbit.task.block_triage",
                    AuditEventStatus::Failure,
                    Some(&message),
                ),
                FailureClass::Unexpected,
                "a landing fault stays unexpected: {message}"
            );
        }
    }

    // A wrapped cause typed as a refusal keeps its own class.
    let typed = "answer_not_applicable: the handoff cannot land (policy denied: \
                 task_landing_refused: task 'T' did not land: an unsettled handoff claim owns \
                 completion); nothing was applied and the request stays open";
    assert_eq!(
        classify_failure(
            "orbit.task.block_triage",
            AuditEventStatus::Failure,
            Some(typed),
        ),
        FailureClass::Denied
    );

    for quoted in [
        "plugin graph.build failed: stderr: answer_not_applicable: nothing to answer",
        "execution failed: cli subprocess exited with code 1\nstderr tail:\n\
         answer_not_applicable: option `1` cannot be applied",
    ] {
        assert_eq!(
            classify_failure(
                "orbit.task.block_triage",
                AuditEventStatus::Failure,
                Some(quoted),
            ),
            FailureClass::Unexpected,
            "a quoted code inside another failure stays unexpected: {quoted}"
        );
    }
}

#[test]
fn attention_wire_refusals_are_denied_but_other_remote_errors_and_quotes_stay_unexpected() {
    let refusals = [
        "remote tool failed (candidate_read_not_permitted): Omit candidate_read; \
         it is reserved for the federated aggregator",
        "remote tool failed (scope_not_permitted): A bound MCP session may read only \
         its workspace and cannot select all or host",
        "remote tool failed (wait_grant_not_permitted): A wait grant can be minted \
         only by a session holding a capability grant, for a read that names no host \
         and is not the federated aggregator's",
    ];
    for refusal in refusals {
        for message in [
            refusal.to_string(),
            format!("execution failed: {refusal}"),
            format!("v2 job dispatch: {refusal}"),
            format!("deterministic action `attention_read` failed: {refusal}"),
            format!(
                "execution failed: v2 job dispatch: deterministic action `attention_read` \
                 failed: execution failed: {refusal}"
            ),
            format!(
                "Remote tool failed{}",
                &refusal["remote tool failed".len()..]
            ),
        ] {
            assert_eq!(
                classify_failure("orbit.attention", AuditEventStatus::Failure, Some(&message)),
                FailureClass::Denied,
                "a primary attention wire refusal is denied: {message}"
            );
        }

        // Quoted mid-message, wrapped inside another `remote tool failed (...)`
        // error, or appearing only in a CLI stderr tail stays unexpected.
        for quoted in [
            format!(
                "execution failed: plugin tool 'guard.run' exited with 1: retry after {refusal}"
            ),
            format!("execution failed: remote tool failed (execution_failed): {refusal}"),
            format!("cli subprocess exited with code 1\nstderr tail:\n{refusal}"),
        ] {
            assert_eq!(
                classify_failure("orbit.attention", AuditEventStatus::Failure, Some(&quoted)),
                FailureClass::Unexpected,
                "a quoted or stderr-tail attention refusal stays unexpected: {quoted}"
            );
        }
    }

    // Other `remote tool failed (<code>): ...` errors and missing-colon forms
    // stay unexpected.
    for other in [
        "remote tool failed (execution_failed): store busy",
        "remote tool failed (lock_busy): task write lock is held",
        "remote tool failed (other_not_permitted): not allowed",
        "remote tool failed (candidate_read_not_permitted) without colon",
    ] {
        assert_eq!(
            classify_failure("orbit.attention", AuditEventStatus::Failure, Some(other)),
            FailureClass::Unexpected,
            "an unrelated remote tool error stays unexpected: {other}"
        );
    }
}

#[test]
fn no_publication_binding_refusals_are_expected_but_quotes_stay_unexpected() {
    let owner = "workspace error: workspace 'ws_orbit' has no publication binding; \
                 run `orbit workspace publication bind` first";
    let replica = "workspace error: workspace 'ws_replica' has no publication binding on this \
                   replica checkout; publication bindings are owner-local: run \
                   `orbit task publication status` or `orbit workspace publication bind` \
                   on the owner checkout (owner machine 'hm_9ca6004473492f06')";
    let replica_unknown_owner = concat!(
        "workspace error: workspace 'ws_replica' has no publication binding on this replica ",
        "checkout; publication bindings are owner-local: run `orbit task publication status` ",
        "or `orbit workspace publication bind` on the owner checkout (owner machine '(unknown)')",
    );

    for refusal in [owner, replica, replica_unknown_owner] {
        for surface in ["task publication-status", "workspace publication-rebind"] {
            assert_eq!(
                classify_failure(surface, AuditEventStatus::Failure, Some(refusal)),
                FailureClass::Expected,
                "a no-publication-binding refusal is expected: {surface} {refusal}"
            );
        }
        for wrapped in [
            format!("execution failed: {refusal}"),
            format!("v2 job dispatch: {refusal}"),
            format!(
                "execution failed: v2 job dispatch: deterministic action `publication_status` \
                 failed: execution failed: {refusal}"
            ),
            format!("Workspace error{}", &refusal["workspace error".len()..]),
            format!("{refusal}\n"),
        ] {
            assert_eq!(
                classify_failure(
                    "task publication-status",
                    AuditEventStatus::Failure,
                    Some(&wrapped),
                ),
                FailureClass::Expected,
                "a wrapped, mixed-case, or trailing-newline no-binding refusal is expected: {wrapped}"
            );
        }
        assert_eq!(
            classify_failure(
                "task publication-status",
                AuditEventStatus::Denied,
                Some(refusal),
            ),
            FailureClass::Denied,
            "explicit denied status remains higher priority than a no-binding refusal"
        );
    }

    for unexpected in [
        "workspace error: workspace 'ws_orbit' is not registered".to_string(),
        "workspace error: workspace 'ws_orbit' has no local checkout".to_string(),
        "workspace error: invalid registry: publication binding for workspace 'ws_orbit': bad remote"
            .to_string(),
        "workspace error: workspace 'ws_orbit' has no publication binding".to_string(),
        format!("{owner}; extra detail"),
        format!("{replica}; extra detail"),
        format!("workspace error: upstream lookup failed: {owner}"),
        format!("execution failed: plugin tool 'pub.check' exited with 1: {owner}"),
        format!("execution failed: plugin tool 'pub.check' exited with 1: {replica}"),
        format!("cli subprocess exited with code 1\nstderr tail:\n{owner}"),
        format!("cli subprocess exited with code 1\nstderr tail:\n{replica}"),
        "workspace error: workspace 'ws_a' failed; workspace 'ws_b' has no publication binding; \
         run `orbit workspace publication bind` first"
            .to_string(),
        "workspace error: workspace '' has no publication binding; \
         run `orbit workspace publication bind` first"
            .to_string(),
        "workspace error: workspace 'ws_replica' has no publication binding on this replica \
         checkout; publication bindings are owner-local: run `orbit task publication status` \
         or `orbit workspace publication bind` on the owner checkout (owner machine '')"
            .to_string(),
    ] {
        assert_eq!(
            classify_failure(
                "task publication-status",
                AuditEventStatus::Failure,
                Some(&unexpected),
            ),
            FailureClass::Unexpected,
            "another workspace error, suffixed text, quoted copy, or malformed token stays unexpected: {unexpected}"
        );
    }
}

#[test]
fn section_gap_draft_handoff_landings_are_expected_but_quotes_stay_unexpected() {
    let first_round_tail = "next action: return the claim for one automatic repair round. \
                            Fill the named sections or required fields, then resume pr_open \
                            to refresh the body and mark the PR ready before a new validated \
                            handoff";
    let requeue_tail = "next action: return the preserved candidate to the backlog for a repair \
                        round. Fill the named sections or required fields, then resume pr_open \
                        to refresh the body and mark the PR ready before a new validated handoff";
    let summaries = [
        "missing required fields: Validation",
        "missing required sections: Rollback",
        "missing required sections: Rollback, Summary; missing required fields: Validation",
    ];

    for summary in summaries {
        let first_round_reason = format!(
            "handoff_land: pull request #42 is still a section-gap draft; {summary}; \
             {first_round_tail}"
        );
        for message in [
            format!(
                "deterministic action `handoff_land` failed: execution failed: {first_round_reason}"
            ),
            format!(
                "deterministic action handoff_land failed: execution failed: {first_round_reason}"
            ),
            format!("deterministic action `handoff_land` failed: {first_round_reason}"),
            format!(
                "execution failed: deterministic action `handoff_land` failed: \
                 execution failed: {first_round_reason}"
            ),
            format!(
                "execution failed: v2 job dispatch: deterministic action `handoff_land` \
                 failed: execution failed: {first_round_reason}"
            ),
            format!(
                "Deterministic action `handoff_land` failed: execution failed: \
                 {first_round_reason}\n"
            ),
        ] {
            assert_eq!(
                classify_failure(
                    "job run-pipeline-worker",
                    AuditEventStatus::Failure,
                    Some(&message),
                ),
                FailureClass::Expected,
                "first-round section-gap draft stop is expected: {message}"
            );
        }

        let requeue_reason = format!(
            "handoff_land: pull request #42 is still a section-gap draft; {summary}; {requeue_tail}"
        );
        for message in [
            format!("deterministic action `handoff_land` refused: {requeue_reason}"),
            format!("deterministic action handoff_land refused: {requeue_reason}"),
            format!(
                "execution failed: deterministic action `handoff_land` refused: {requeue_reason}"
            ),
            format!(
                "execution failed: v2 job dispatch: deterministic action `handoff_land` \
                 failed: execution failed: deterministic action `handoff_land` refused: \
                 {requeue_reason}"
            ),
            format!("Deterministic action `handoff_land` refused: {requeue_reason}\n"),
        ] {
            assert_eq!(
                classify_failure(
                    "job run-pipeline-worker",
                    AuditEventStatus::Failure,
                    Some(&message),
                ),
                FailureClass::Expected,
                "spent-repair section-gap draft requeue is expected: {message}"
            );
        }
    }

    let first_round_reason = format!(
        "handoff_land: pull request #42 is still a section-gap draft; missing required fields: \
         Validation; {first_round_tail}"
    );
    let requeue_reason = format!(
        "handoff_land: pull request #42 is still a section-gap draft; missing required fields: \
         Validation; {requeue_tail}"
    );
    let first_round_msg = format!(
        "deterministic action `handoff_land` failed: execution failed: {first_round_reason}"
    );
    let requeue_msg = format!("deterministic action `handoff_land` refused: {requeue_reason}");

    assert_eq!(
        classify_failure(
            "job run-pipeline-worker",
            AuditEventStatus::Denied,
            Some(&first_round_msg),
        ),
        FailureClass::Denied,
        "explicit denied status remains higher priority than a section-gap draft stop"
    );

    // Denial wording in a missing section or field name does not override the stop.
    let denial_in_field = format!(
        "deterministic action `handoff_land` failed: execution failed: handoff_land: \
         pull request #42 is still a section-gap draft; missing required fields: \
         Permission denied check; {first_round_tail}"
    );
    assert_eq!(
        classify_failure(
            "job run-pipeline-worker",
            AuditEventStatus::Failure,
            Some(&denial_in_field),
        ),
        FailureClass::Expected,
        "denial wording inside a section-gap summary does not override the expected stop"
    );

    for unexpected in [
        // Forge or transport errors quoting either rendering.
        format!(
            "deterministic action `handoff_land` failed: execution failed: gh pr view failed: \
             {first_round_reason}"
        ),
        format!(
            "deterministic action `handoff_land` refused: \
             delivery_forge_observation_unavailable: completion could not read the forge \
             ({requeue_reason})"
        ),
        format!("execution failed: plugin tool 'landing.refresh' exited with 1: {first_round_msg}"),
        format!("execution failed: plugin tool 'landing.refresh' exited with 1: {requeue_msg}"),
        format!("cli subprocess exited with code 1\nstderr tail:\n{first_round_msg}"),
        format!("cli subprocess exited with code 1\nstderr tail:\n{requeue_msg}"),
        // Wrong outer action wrapper or double inner wrapper.
        format!(
            "deterministic action `candidate_land` failed: execution failed: {first_round_msg}"
        ),
        format!(
            "deterministic action `handoff_land` failed: execution failed: execution failed: \
             {first_round_reason}"
        ),
        // Swapped wrapper/action pairings.
        format!("deterministic action `handoff_land` refused: {first_round_reason}"),
        format!("deterministic action `handoff_land` failed: execution failed: {requeue_reason}"),
        // Malformed PR number, summary, or extra trailing text.
        format!(
            "deterministic action `handoff_land` failed: execution failed: handoff_land: \
             pull request #abc is still a section-gap draft; missing required fields: \
             Validation; {first_round_tail}"
        ),
        format!(
            "deterministic action `handoff_land` failed: execution failed: handoff_land: \
             pull request # is still a section-gap draft; missing required fields: \
             Validation; {first_round_tail}"
        ),
        format!(
            "deterministic action `handoff_land` failed: execution failed: handoff_land: \
             pull request #42 is still a section-gap draft; missing required fields: ; \
             {first_round_tail}"
        ),
        format!(
            "deterministic action `handoff_land` failed: execution failed: handoff_land: \
             pull request #42 is still a section-gap draft; missing required sections: Rollback; \
             extra note; {first_round_tail}"
        ),
        format!(
            "deterministic action `handoff_land` failed: execution failed: handoff_land: \
             pull request #42 is still a section-gap draft; missing required sections: ; \
             missing required fields: Validation; {first_round_tail}"
        ),
        format!(
            "deterministic action `handoff_land` failed: execution failed: handoff_land: \
             pull request #42 is still a section-gap draft; unknown gap: foo; {first_round_tail}"
        ),
        format!("{first_round_msg}; retry landing"),
        format!("{requeue_msg}; retry landing"),
    ] {
        assert_eq!(
            classify_failure(
                "job run-pipeline-worker",
                AuditEventStatus::Failure,
                Some(&unexpected),
            ),
            FailureClass::Unexpected,
            "a quoted, malformed, mismatched, or suffixed section-gap draft stays unexpected: {unexpected}"
        );
    }
}

#[test]
fn quoted_pr_complete_refusals_stay_unexpected_and_wrapped_holds_stay_expected() {
    let draft = "pr_complete: pull request #42 cannot be merged (the pull request is still a \
                 draft); the task stays in review";
    let check_repair = "admitted check repair ran step_failure_recovery and it did not repair \
                        the head; the run holds";
    let deadline = "workflow prerequisite evidence is unavailable (completion deadline expired)";
    let footprint = "footprint_unavailable: `task_pr_pipeline` may edit the resumed published \
                     delivery only once its context locks are free";

    for quoted in [
        format!(
            "execution failed: plugin tool 'guard.run' exited with 1: deterministic action \
             `pr_complete` refused: {draft}"
        ),
        format!(
            "execution failed: plugin tool 'guard.run' exited with 1: deterministic action \
             `pr_complete` refused: {check_repair}"
        ),
        format!(
            "execution failed: v2 job dispatch: plugin tool 'guard.run' exited with 1: \
             deterministic action `pr_complete` refused: {draft}"
        ),
    ] {
        assert_eq!(
            classify_failure(
                "job run-pipeline-worker",
                AuditEventStatus::Failure,
                Some(&quoted),
            ),
            FailureClass::Unexpected,
            "a pr_complete refusal quoted inside another failure stays unexpected: {quoted}"
        );
    }

    for held in [
        format!(
            "execution failed: v2 job dispatch: deterministic action `pr_complete` refused: {draft}"
        ),
        format!(
            "execution failed: v2 job dispatch: deterministic action pr_complete refused: {check_repair}"
        ),
        format!(
            "execution failed: v2 job dispatch: deterministic action `pr_complete` refused: {deadline}"
        ),
        format!(
            "v2 job dispatch: execution failed: deterministic action `pr_complete` refused: {deadline}"
        ),
        format!("execution failed: v2 job dispatch: {footprint}"),
        format!(
            "execution failed: v2 job dispatch: deterministic action `task_pr_pipeline` failed: {footprint}"
        ),
    ] {
        assert_eq!(
            classify_failure(
                "job run-pipeline-worker",
                AuditEventStatus::Failure,
                Some(&held),
            ),
            FailureClass::Expected,
            "a dispatch-wrapped delivery hold stays expected: {held}"
        );
    }
}
