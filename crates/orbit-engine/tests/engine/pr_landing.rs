// Drives a `#!/bin/sh` substitute `gh` from every test.
#![cfg(unix)]
#![allow(missing_docs)]
// Integration fixtures exercise public behavior and unwrap setup invariants.
#![allow(clippy::expect_used, clippy::unwrap_used)]
//! PR landing, merge gating and required validation through the engine's deterministic actions.
//! The shared fixture runs a substitute `gh` over a real bare remote.

mod absent_check_runs;
mod absent_context;
#[path = "pr_landing_fixture/accepted_landing.rs"]
mod accepted_landing;
#[path = "pr_landing/auto_fix/scenarios.rs"]
mod auto_fix;
mod check_annotations;
#[path = "pr_landing_fixture/checkout.rs"]
mod checkout;
mod ci_rerun;
mod completion_observation;
mod completion_reader;
mod configured_gate;
mod conventions;
mod draft_handoff;
mod flaky;
mod held_task;
#[path = "pr_landing_fixture/host.rs"]
mod host;
mod infrastructure;
#[path = "pr_landing_fixture/isolation.rs"]
mod isolation;
#[path = "pr_landing/pull_request/transport.rs"]
mod landing_transport;
mod mentions;
mod merge_conflict;
mod merge_in_progress;
mod merge_quota;
mod owed_evidence;
mod owed_hosted_check;
mod review_watch;
#[cfg(target_os = "linux")]
mod stable_build_mount;
#[path = "pr_landing_fixture/validation.rs"]
mod validation;

use chrono::Utc;
use orbit_common::process::run_bounded_capped;
use orbit_common::{OrbitError, PrivateVcsFailureClass, RecoverableVcsConflict, test_env};
use orbit_engine::activity_job::{V2ActivityCatalog, load_activity_asset, load_job_asset};
use orbit_engine::{
    BaseSyncMode, BaselineHoldStatus, ClaimedKnownRed, DispatchError, KnownRedUnconfirmed,
    RebaseRecoveryAttemptScope, TaskAutomationUpdate, baseline_hold_status,
    execute_deterministic_action, execute_job_with_resume, resolve_job_catalog_refs_for_execution,
    review_gate, run_private_vcs_operation, verify_claimed_known_red,
};
use orbit_engine::{Recovery, ReviewGate, RunLifecycle};
use orbit_exec::{LoginShell, ValidationEnvPolicy, ValidationEnvironment};
use orbit_types::task::{
    ContextWideningStep, ExternalRef, GITHUB_PR_EXTERNAL_REF_SYSTEM, TaskComment, TaskDecision,
    TaskHistoryEntry, TaskStatus,
};
use orbit_types::workflow::activity_job::{ActivityV2, ActivityV2Spec, DeterministicSpec};
use orbit_types::workflow::handoff::{
    HandoffDelivery, HandoffReviewDisposition, HandoffValidationLog,
};
use orbit_types::workflow::{
    AgentBlocker, BASELINE_RED_HOLD_EVENT, BUBBLEWRAP_NAMESPACE_PROBE, BaselineRedHold,
    ClaimFailureClass, DEFERRED_SANDBOX_ARTIFACT, DeliveryRefusal, EvidenceHostOs, HeldFailure,
    JobV2, JobV2StepBody, KNOWN_RED_VALIDATION_EVENT, KnownRedValidation,
    PR_AUTO_FIX_ADMITTED_EVENT, PR_AUTO_FIX_BUDGET, PR_AUTO_FIX_PUSHED_EVENT,
    PR_BASE_UPDATE_RESERVED_EVENT, PS_EXEC_PROBE, PipelineState, PrAutoFixAttempt,
    PrAutoFixBlocker, PrAutoFixPush, PrBaseUpdateReservation, ProviderFailureClass,
    REVIEW_MANIFEST_ARTIFACT, REVIEW_REPORT_ARTIFACT, ReviewBudget, ReviewConsumption,
    ReviewGateAdmissionOutput, ReviewGateAdmitted, ReviewGateDecision, ReviewGateRefusal,
    ReviewGateReviewer, ReviewTiming, ReviewVerdict, SEATBELT_APPLY_PROBE, is_baseline_red_failure,
    is_task_blocked_by_agent, is_validation_environment_failure, pr_auto_fix_attempts,
    provider_failure_text, task_blocked_by_agent_message,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::Duration;

use super::v2_runtime::{build_writer_and_sinks, job_asset, workspace_root};
use crate::v2_worktree_lifecycle::preparation;
use checkout::{
    Fixture, advance_remote_branch, commit_local, delete_remote_branch, git, merge_remote_head,
    open_pr_files, path_str, remote_ref,
};
use host::{
    DeliveryHost, Res, action, action_err, action_ok, failed_validation_logs, failure_handoff_ok,
    failure_input, fx_host, fx_host_gate, fx_host_requiring, locked, open_ok, open_review, task,
    validate_err, validate_ok, validation_routes,
};
use isolation::{in_fresh_row, run_named_row, run_rows};
use validation::{
    Gate, bwrap_notice, nextest_failures, ps_notice, reported_tests, seatbelt_notice,
};

pub(super) use absent_context::adopted_policy_cases;

/// One table row per line: expands to an array of `(name, fields...)` tuples.
macro_rules! rows_by_name {
    ($($name:expr => ($($field:expr),+));+ $(;)?) => {
        [$(($name, $($field),+)),+]
    };
}

macro_rules! scenario_rows {
    ($($scenario:ident),+ $(,)?) => {
        [ $((stringify!($scenario), $scenario as fn(&Path))),+ ]
    };
}

// Wrapper tables: each `#[test]` runs its scenarios in one isolated child (see `isolated`); scenario names double as their row names.
macro_rules! container_groups {
    ($($name:ident => [$($s:ident),+]),+ $(,)?) => { $(
        fn $name(sandbox: &Path) {
            run_rows(sandbox, &scenario_rows![$($s),+]);
        }
    )+ };
}

macro_rules! test_groups {
    ($($name:ident => [$($s:ident),+ $(,)?]),+ $(,)?) => { $(
        #[test]
        fn $name() {
            isolated(stringify!($name), |sandbox| {
                run_rows(sandbox, &scenario_rows![$($s),+]);
            });
        }
    )+ };
}

macro_rules! row_groups {
    ($runner:ident; $($name:ident => [$($row:literal),+]),+ $(,)?) => { $(
        fn $name(_sandbox: &Path) { $runner(stringify!($name), &[$($row),+]); }
    )+ };
    (test $runner:ident; $($name:ident => [$($row:literal),+]),+ $(,)?) => { $(
        #[test]
        fn $name() { $runner(stringify!($name), &[$($row),+]); }
    )+ };
}

const BASE: &str = "agent-main";

const BRANCH: &str = "orbit/landing-candidate";

const RUN_ID: &str = "jrun-landing";

const TASK_ID: &str = "T-LANDING";

const PR_NUMBER: &str = "42";

// Synchronous merge refused by a concurrent base landing [ORB-14205]
const MERGE_CALL: &str = "api repos/{owner}/{repo}/pulls/42/merge";

const BASE_MODIFIED: &str =
    "gh: Base branch was modified. Review and try the merge again. (HTTP 405)";

const MINIMAL_PATH: &str = "/usr/bin:/bin";

const PROFILE_TOOL: &str = "orbit-profile-lint-13987";

const GATE_SUMMARY: &str = ".orbit/tmp/gate-summary.json";

/// A conflicted file as `candidate_resume` leaves it after a squash merge.
const ADOPTION_CONFLICT: &str =
    "base\n<<<<<<< HEAD\nbase side\n=======\ncandidate side\n>>>>>>> 0123abc\n";

// A red base and network flakes [ORB-14258]
const RED_LINT: &str = "make ci-lint";

const RED_TESTS: &str = "make ci-test";

// Reuse the existing runner and suite identities for the observed six-vs-one shape and mixed failures. Both delivery routes must make the same decision.
const BOTH_RED: &[&str] = &["suite::broken", "suite::flaky"];

const SIX_RED: &[&str] = &[
    "orbit-core suite::broken",
    "orbit-core suite::flaky",
    "orbit-core suite::added",
    "orbit-engine suite::broken",
    "orbit-engine suite::flaky",
    "orbit-engine suite::added",
];

const KNOWN_RED_CASES: &[KnownRedCase<'_>] = &rows_by_name! {
    "equal" => (BOTH_RED, None, Some(BOTH_RED));
    "subset" => (BOTH_RED, Some(&["suite::flaky"]), Some(&["suite::flaky"]));
    "shared-plus-new" => (BOTH_RED, Some(&["suite::broken", "suite::flaky", "suite::added"]), None);
    "disjoint-six-vs-one" => (&["suite::broken"], Some(SIX_RED), None);
    "candidate-unknown" => (&["suite::broken"], Some(&[]), None);
    "base-unknown" => (&[], Some(&["suite::added"]), None);
    "both-unknown" => (&[], None, None)
};

// A base that advances after completion's conflict recovery [ORB-14393]
const COMPLETE_STEP: &str = "complete_pr";

const FEATURE: &str = "src/feature.txt";

const WORKTREE_FAILURE: &str = "could not resolve host: github.com while fetching the base";

/// A known-red case: its name, the base's tests, the candidate's tests (`None` fails exactly as the base), and the tests it proceeds with as known red (`None` requires candidate repair or a base hold).
type KnownRedCase<'a> = (
    &'a str,
    &'a [&'a str],
    Option<&'a [&'a str]>,
    Option<&'a [&'a str]>,
);

fn isolated(test: &str, body: impl FnOnce(&Path)) {
    isolation::isolated(module_path!(), test, body);
}

// Merge gating
fn assert_held_without_pr(fx: &Fixture, handoff: &Value, remote_before: &str, case: &str) {
    assert_eq!(handoff["pr_created"], false, "{case}");
    assert_eq!(handoff["candidate_preserved"], true, "{case}");
    assert_eq!(fx.forge_state("pr-head"), None, "{case}: no PR is opened");
    assert_eq!(fx.remote_tip(BRANCH), remote_before, "{case}");
}

/// A held handoff that committed what the agent left and carried it to its durable ref, leaving the task status for run finalization.
fn assert_committed_held(
    fx: &Fixture,
    host: &DeliveryHost,
    handoff: &Value,
    head_before: &str,
    remote_before: &str,
    case: &str,
) {
    assert_held_without_pr(fx, handoff, remote_before, case);
    assert_ne!(fx.head(), head_before, "{case}: the candidate is committed");
    assert_eq!(handoff["head_sha"], fx.head(), "{case}");
    assert_eq!(fx.durable_candidate(handoff), fx.head(), "{case}");
    assert_eq!(host.status(TASK_ID), TaskStatus::InProgress, "{case}");
}

fn sha256_hex(bytes: &[u8]) -> String {
    orbit_common::security::release::sha256_hex(bytes)
}

fn baseline_red(message: &str) -> bool {
    is_baseline_red_failure(None, Some(message))
}

fn env_failure(message: &str) -> bool {
    is_validation_environment_failure(None, Some(message))
}

/// `old` for `old_reads` reads, then `new`.
fn scripted_heads(old: &str, new: &str, old_reads: usize) -> Vec<String> {
    let mut heads = vec![old.to_string(); old_reads];
    heads.push(new.to_string());
    heads
}

/// The clean-refusal invariants: no merge was requested, the remote base did not move, the PR was not merged, no landing was recorded, and the task status is unchanged.
fn assert_nothing_landed(fx: &Fixture, host: &DeliveryHost, status: TaskStatus, case: &str) {
    assert!(fx.merge_requests().is_empty(), "{case}: no merge request");
    assert_eq!(fx.remote_tip(BASE), fx.base_sha, "{case}: base unchanged");
    assert_eq!(fx.forge_state("merged"), None, "{case}: PR not merged");
    assert!(host.landings().is_empty(), "{case}: no landing recorded");
    assert_eq!(host.status(TASK_ID), status, "{case}: status unchanged");
}

fn assert_no_merge_or_landing(fx: &Fixture, host: &DeliveryHost, status: TaskStatus, case: &str) {
    assert!(fx.merge_requests().is_empty(), "{case}: no merge request");
    assert!(host.landings().is_empty(), "{case}: no landing recorded");
    assert_eq!(host.status(TASK_ID), status, "{case}: status unchanged");
}

fn squash(head: &str) -> Vec<String> {
    vec![format!("sha={head} merge_method=squash")]
}

fn assert_landed_exactly(fx: &Fixture, host: &DeliveryHost, head: &str, case: &str) {
    assert_eq!(fx.merge_requests(), squash(head), "{case}");
    // [ORB-25009] The squash carries Orbit's composed message, never the
    // forge default.
    let titles = fx.forge_lines("merge-titles");
    assert!(
        titles.len() == 1 && titles[0].ends_with(" (#42)"),
        "{case}: composed squash title {titles:?}"
    );
    orbit_types::workflow::validate(&format!(
        "{}\n\n{}",
        titles[0],
        fx.forge_state("merge-message").unwrap_or_default()
    ))
    .unwrap_or_else(|violation| panic!("{case}: squash message {violation}"));
    assert_eq!(host.status(TASK_ID), TaskStatus::Done, "{case}");
}

/// Regression for ORB-14315: provider metadata may lag a verified lease-push, but both the merge mutation and review landing must keep the new exact SHA.
fn previous_published_head_metadata_lag_keeps_exact_delivery_and_review_pins(sandbox: &Path) {
    // Review presence and bounded reread count are independent: retain both routes and both counts without their Cartesian product.
    for (reviewed, stale_reads) in [(true, 2), (false, 1)] {
        let (fx, host) = fx_host(sandbox);
        open_review(&fx, &host);
        let mut input = fx.republished_completion_input(&host);
        let candidate = input["published_head_sha"].as_str().unwrap().to_string();
        if !reviewed {
            input.as_object_mut().unwrap().remove("reviewed_head_sha");
        }
        let mut heads = vec![fx.candidate.as_str(); stale_reads];
        heads.push(&candidate);
        fx.script_heads(&heads, Some(&candidate));
        let before = fx.status_reads();
        let completed = action_ok(&host, "pr_complete", &input);
        assert_eq!(completed["merge"]["stale_head_observations"], stale_reads);
        assert_eq!(completed["merge"]["waited_seconds"], stale_reads * 5);
        assert_eq!(fx.status_reads() - before, stale_reads + 2);
        assert_eq!(fx.merge_requests(), squash(&candidate));
        assert_eq!(
            completed["merge"]["delivery_evidence"]["head_sha"],
            candidate
        );
        assert_eq!(host.status(TASK_ID), TaskStatus::Done);
        if reviewed {
            assert_eq!(host.landings()[0].reviewed_head_sha, candidate);
        } else {
            assert!(host.landings().is_empty());
        }
    }
}

#[test]
fn previous_published_head_metadata_lag_refuses_unverified_or_persistent_heads() {
    isolated(
        "previous_published_head_metadata_lag_refuses_unverified_or_persistent_heads",
        |sandbox| {
            for case in "persistent review_only time_cap third_head third_after_old remote_missing remote_missing_branch_unknown remote_missing_branch_missing remote_missing_branch_at_previous remote_moved_after_old review_mismatch review_only_third no_checkpoint".split_whitespace() {
                assert_previous_head_refusal(sandbox, case, false);
            }
        },
    );
}

/// Regression for ORB-14663: after a verified lease-push, `refs/pull/<N>/head` may briefly name the previous head too.
fn previous_published_head_pull_ref_lag_settles_with_exact_merge_pin(sandbox: &Path) {
    // Reads that still report the previous head: (metadata, pull ref).
    for (metadata_old_reads, pull_ref_old_reads) in [(2, 2), (1, 2)] {
        let (fx, host) = fx_host(sandbox);
        open_review(&fx, &host);
        let input = fx.republished_completion_input(&host);
        let candidate = input["published_head_sha"].as_str().unwrap().to_string();
        assert_eq!(fx.remote_tip(BRANCH), candidate, "branch ref is replaced");
        let metadata = scripted_heads(&fx.candidate, &candidate, metadata_old_reads);
        let pull_ref = scripted_heads(&fx.candidate, &candidate, pull_ref_old_reads);
        fx.script_heads(
            &metadata.iter().map(String::as_str).collect::<Vec<_>>(),
            Some(&fx.candidate),
        );
        fx.write_forge("remote-heads", pull_ref.join("\n") + "\n");
        let before = fx.status_reads();
        let completed = action_ok(&host, "pr_complete", &input);
        assert_eq!(
            completed["merge"]["stale_head_observations"],
            pull_ref_old_reads
        );
        assert_eq!(completed["merge"]["waited_seconds"], pull_ref_old_reads * 5);
        assert_eq!(fx.status_reads() - before, pull_ref_old_reads + 2);
        assert_landed_exactly(&fx, &host, &candidate, "candidate");
    }
}

/// Regression for ORB-23811: right after Orbit's own replacement push, `refs/pull/<N>/head` can be momentarily absent while the task branch already names the candidate. That absence is lag, so completion polls until the ref settles on the candidate.
fn previous_published_head_absent_pull_ref_settles_with_exact_merge_pin(sandbox: &Path) {
    let (fx, host) = fx_host(sandbox);
    open_review(&fx, &host);
    let input = fx.republished_completion_input(&host);
    let candidate = input["published_head_sha"].as_str().unwrap().to_string();
    assert_eq!(fx.remote_tip(BRANCH), candidate, "branch ref is replaced");
    fx.script_heads(&[&fx.candidate, &candidate], Some(&candidate));
    fx.write_forge("remote-heads", format!("absent\n{candidate}\n"));
    let before = fx.status_reads();
    let completed = action_ok(&host, "pr_complete", &input);
    assert_eq!(completed["merge"]["stale_head_observations"], 1);
    assert_eq!(completed["merge"]["waited_seconds"], 5);
    assert_eq!(fx.status_reads() - before, 3);
    assert_landed_exactly(&fx, &host, &candidate, "candidate");
}

/// Both lag observers are fail-closed: only the known previous head may be
/// retried, while the task branch is still at the candidate and within bounds.
#[allow(
    clippy::print_stderr,
    reason = "the isolated row log reads the scenario name from stderr when this refusal case fails"
)]
fn assert_previous_head_refusal(sandbox: &Path, case: &str, pull: bool) {
    eprintln!(
        "scenario: {} {case}",
        if pull { "pull-ref" } else { "metadata" }
    );
    let (fx, host) = fx_host(sandbox);
    open_review(&fx, &host);
    let mut input = fx.republished_completion_input(&host);
    let candidate = input["published_head_sha"].as_str().unwrap().to_string();
    let mut metadata = vec![fx.candidate.clone()];
    let mut pull_ref = vec![fx.candidate.clone()];
    let mut remote = Some(if pull {
        fx.candidate.clone()
    } else {
        candidate.clone()
    });
    let (expected_reads, error_code) = match case {
        "persistent" | "persistent_after_metadata" | "review_only" => {
            input["max_wait_seconds"] = json!(240);
            if case == "persistent_after_metadata" {
                metadata.push(candidate.clone());
            }
            if case == "review_only" {
                input.as_object_mut().unwrap().remove("published_head_sha");
            }
            (
                4,
                if case == "review_only" {
                    "review_gate_stale"
                } else {
                    "delivery_evidence_stale"
                },
            )
        }
        "time_cap" => {
            input["max_wait_seconds"] = json!(8);
            (2, "delivery_evidence_stale")
        }
        "third_head" | "review_only_third" => {
            metadata = vec![fx.base_sha.clone()];
            if case == "review_only_third" {
                input.as_object_mut().unwrap().remove("published_head_sha");
            }
            (
                1,
                if case == "review_only_third" {
                    "review_gate_stale"
                } else {
                    "delivery_evidence_stale"
                },
            )
        }
        "third_after_old" => {
            metadata.push(fx.base_sha.clone());
            (2, "delivery_evidence_stale")
        }
        // An absent pull ref with the task branch at the candidate is lag
        // (ORB-23811), so it polls until the bounded wait is spent.
        "remote_missing" => {
            remote = None;
            input["max_wait_seconds"] = json!(240);
            (4, "delivery_evidence_stale")
        }
        "remote_missing_branch_unknown" => {
            remote = None;
            input.as_object_mut().unwrap().remove("head");
            fx.write_forge("pr-head", "");
            (1, "delivery_evidence_stale")
        }
        // Without independent branch evidence an absent pull ref refuses at once.
        "remote_missing_branch_missing" => {
            remote = None;
            fx.remote_git(&["update-ref", "-d", &format!("refs/heads/{BRANCH}")]);
            (1, "delivery_evidence_stale")
        }
        "remote_missing_branch_at_previous" => {
            remote = None;
            fx.remote_git(&["update-ref", &format!("refs/heads/{BRANCH}"), &fx.candidate]);
            (1, "delivery_evidence_stale")
        }
        "remote_moved_after_old" => {
            metadata.push(candidate.clone());
            pull_ref = vec![candidate.clone(), fx.candidate.clone()];
            (2, "delivery_evidence_stale")
        }
        "review_mismatch" => {
            metadata = vec![candidate.clone()];
            input["reviewed_head_sha"] = json!(fx.candidate);
            (1, "review_gate_stale")
        }
        "no_checkpoint" | "previous_unknown" => {
            input
                .as_object_mut()
                .unwrap()
                .remove("previous_published_head_sha");
            (1, "delivery_evidence_stale")
        }
        "pull_ref_third" | "pull_ref_third_after_old" => {
            if case == "pull_ref_third" {
                pull_ref = vec![fx.base_sha.clone()];
                (1, "delivery_evidence_stale")
            } else {
                pull_ref.push(fx.base_sha.clone());
                metadata.push(fx.candidate.clone());
                (2, "delivery_evidence_stale")
            }
        }
        "branch_missing" => {
            fx.remote_git(&["update-ref", "-d", &format!("refs/heads/{BRANCH}")]);
            (1, "delivery_evidence_stale")
        }
        "branch_at_previous" => {
            fx.remote_git(&["update-ref", &format!("refs/heads/{BRANCH}"), &fx.candidate]);
            (1, "delivery_evidence_stale")
        }
        "previous_empty" | "previous_is_candidate" => {
            input["previous_published_head_sha"] = json!(if case == "previous_empty" {
                ""
            } else {
                &candidate
            });
            (1, "delivery_evidence_stale")
        }
        "ls_remote_fails" => {
            fx.git(&[
                "remote",
                "set-url",
                "origin",
                "/nonexistent/orbit-remote.git",
            ]);
            (1, "delivery_evidence_stale")
        }
        _ => unreachable!("unknown head-refusal case {case}"),
    };
    fx.script_heads(
        &metadata.iter().map(String::as_str).collect::<Vec<_>>(),
        remote.as_deref(),
    );
    if pull || case == "remote_moved_after_old" {
        fx.write_forge("remote-heads", pull_ref.join("\n") + "\n");
    }
    let before = fx.status_reads();
    let error = action_err(&host, "pr_complete", &input);
    let message = error.to_string();
    assert!(message.contains(error_code), "{case}: {message}");
    match case {
        "remote_missing" => {
            assert!(
                message.contains("pull ref 'refs/pull/42/head' is absent after the bounded wait"),
                "{case}: absent pull-ref diagnosis: {message}"
            );
            assert!(
                !message.contains("names the previous head"),
                "{case}: {message}"
            );
        }
        "remote_missing_branch_missing" => {
            assert!(
                message.contains("pull ref 'refs/pull/42/head' is absent and branch"),
                "{case}: absent pull-ref diagnosis: {message}"
            );
            assert!(
                !message.contains("names the previous head"),
                "{case}: {message}"
            );
        }
        "remote_missing_branch_unknown" => {
            assert!(
                message.contains(
                    "pull ref 'refs/pull/42/head' is absent and the task branch is unknown"
                ),
                "{case}: absent pull-ref diagnosis: {message}"
            );
            assert!(
                !message.contains("names the previous head"),
                "{case}: {message}"
            );
        }
        "remote_missing_branch_at_previous" => {
            assert!(
                message.contains("pull ref 'refs/pull/42/head' is absent and branch"),
                "{case}: absent pull-ref diagnosis: {message}"
            );
            assert!(
                !message.contains("names the previous head"),
                "{case}: {message}"
            );
        }
        "persistent" | "persistent_after_metadata" | "time_cap" if pull => assert!(
            message.contains("remote head still names the previous head after the bounded wait"),
            "{case}: previous-head diagnosis changed: {message}"
        ),
        "branch_missing" | "branch_at_previous" if pull => assert!(
            message.contains("remote head still names the previous head and branch"),
            "{case}: previous-head diagnosis changed: {message}"
        ),
        _ => {}
    }
    assert_eq!(fx.status_reads() - before, expected_reads, "{case}");
    assert_nothing_landed(&fx, &host, TaskStatus::Review, case);
}

fn pull_ref_refusal_rows(test: &str, selected: &[&str]) {
    isolated(test, |sandbox| {
        for case in selected {
            assert_previous_head_refusal(sandbox, case, true);
        }
    });
}

fn previous_published_head_metadata_lag_after_in_run_conflict_repair(sandbox: &Path) {
    let (fx, host) = fx_host(sandbox);
    open_review(&fx, &host);
    fx.advance_base();
    fx.script_checks(&["dirty", "success"]);
    fx.script_heads(
        &[&fx.candidate, &fx.candidate, "current"],
        Some(&fx.candidate),
    );
    fx.write_forge("remote-heads", "current\n");
    let mut input = fx.complete_ungated_input();
    input["max_wait_seconds"] = json!(60);
    let completed = action_ok(&host, "pr_complete", &input);
    let repaired = fx.head();
    assert_ne!(repaired, fx.candidate);
    assert_eq!(completed["merge"]["stale_head_observations"], 1);
    assert_eq!(
        completed["merge"]["delivery_evidence"]["head_sha"],
        repaired
    );
    assert_landed_exactly(&fx, &host, &repaired, "repaired");
}

fn pr_open_recovers_a_transient_create_and_reuses_an_ambiguously_created_pr(sandbox: &Path) {
    for (outcome, expected_calls, reused) in rows_by_name! {
        "gateway" => (vec!["pr list", "pr create", "pr list", "pr create", "pr view"], false);
        "applied_gateway" => (vec!["pr list", "pr create", "pr list", "pr view"], true)
    } {
        let (fx, host) = fx_host(sandbox);
        fx.script_creates(&[outcome, "success"]);
        let opened = open_ok(&fx, &host);
        assert_eq!(opened["pr_created"], !reused, "{outcome}");
        assert_eq!(opened["pr_reused"], reused, "{outcome}");
        assert_eq!(opened["pr_number"], PR_NUMBER);
        assert_eq!(fx.forge_calls(), expected_calls, "{outcome}");
        assert_eq!(fx.forge_lines("created-prs").len(), 1, "{outcome}");
        assert_eq!(fx.forge_state("pr-head").as_deref(), Some(BRANCH));
        assert_eq!(fx.forge_state("pr-base").as_deref(), Some(BASE));
        assert!(host.comments(TASK_ID).is_empty());
    }
}

fn pr_open_refuses_a_reused_pr_targeting_another_base(sandbox: &Path) {
    for (case, live_base) in rows_by_name! {
        "retargeted" => (Some("other-base"));
        "unknown" => (None)
    } {
        let (fx, host) = fx_host(sandbox);
        fx.write_forge("pr-head", format!("{BRANCH}\n"));
        if let Some(base) = live_base {
            fx.write_forge("pr-base", format!("{base}\n"));
        } else {
            fx.write_forge("pr-base", format!("{BASE}\n"));
            fx.write_forge("omit-pr-base", "");
        }
        let error = action_err(
            &host,
            "pr_open",
            &fx.open_input(&fx.candidate, &fx.base_sha),
        );
        let message = error.to_string();
        assert!(message.contains("pr reuse refused"), "{case}: {message}");
        if live_base.is_some() {
            assert!(message.contains("other-base"), "{case}: {message}");
            assert!(message.contains(BASE), "{case}: {message}");
        } else {
            assert!(
                message.contains("did not report baseRefName"),
                "{case}: {message}"
            );
        }
        assert!(
            fx.forge_lines("created-prs").is_empty(),
            "{case}: no duplicate PR"
        );
        assert!(
            !fx.forge_calls().iter().any(|call| call == "pr create"),
            "{case}: {message}"
        );
        assert_eq!(host.status(TASK_ID), TaskStatus::InProgress, "{case}");
    }
    // Matching-base reuse still succeeds without creating a second PR.
    let (fx, host) = fx_host(sandbox);
    fx.write_forge("pr-head", format!("{BRANCH}\n"));
    fx.write_forge("pr-base", format!("{BASE}\n"));
    let opened = open_ok(&fx, &host);
    assert_eq!(opened["pr_created"], false);
    assert_eq!(opened["pr_reused"], true);
    assert_eq!(opened["pr_number"], PR_NUMBER);
    assert_eq!(opened["base"], BASE);
    assert!(fx.forge_lines("created-prs").is_empty());
}

fn a_failure_handoff_refuses_a_reused_pr_targeting_another_base(sandbox: &Path) {
    let (fx, host) = fx_host(sandbox);
    fx.write_forge("pr-head", format!("{BRANCH}\n"));
    fx.write_forge("pr-base", "other-base\n");
    fx.write_repo("src/wip.txt", "blocked work\n");
    let error = action_err(
        &host,
        "pr_failure_handoff",
        &json!({
            "failed_step_id": "validate", "error_code": "pipeline_step_failed",
            "error_message": "required validation did not pass", "run_id": RUN_ID,
            "job_input": {"task_ids": [TASK_ID], "base_branch": BASE, "base_sync": "local"},
            "pipeline": {"worktree": {"job_run_id": RUN_ID, "workspace_path": fx.repo},
                "sync_base": {"head": BRANCH, "base": BASE, "base_ref": BASE, "base_sha": fx.base_sha}},
        }),
    );
    let message = error.to_string();
    assert!(message.contains("pr reuse refused"), "{message}");
    assert!(message.contains("other-base"), "{message}");
    assert!(fx.forge_lines("created-prs").is_empty(), "no duplicate PR");
}

fn blocked_completion_reports_only_measured_ancestry_without_stale_ci_provenance(sandbox: &Path) {
    // Behind candidate: ancestry is measured, stale-merge is not asserted.
    let (fx, host) = fx_host(sandbox);
    open_review(&fx, &host);
    fx.advance_base();
    fx.script_checks(&["failure"]);
    let error = action_err(&host, "pr_complete", &fx.complete_input()).to_string();
    assert!(error.contains("commits behind base"), "{error}");
    assert!(
        error.contains("does not establish that red required checks ran against a stale merge ref"),
        "{error}"
    );
    assert!(
        !error.contains("so any red required check ran against a stale merge ref"),
        "{error}"
    );
    assert_no_merge_or_landing(&fx, &host, TaskStatus::Review, "behind");
    // Current candidate: ancestry is measured, current-merge failure is not asserted.
    let (fx, host) = fx_host(sandbox);
    open_review(&fx, &host);
    fx.script_checks(&["failure"]);
    let error = action_err(&host, "pr_complete", &fx.complete_input()).to_string();
    assert!(error.contains("is current with base"), "{error}");
    assert!(
        error.contains("does not establish which merge CI tested"),
        "{error}"
    );
    assert!(
        !error.contains("so this is a failure at the current candidate and base"),
        "{error}"
    );
    assert_nothing_landed(&fx, &host, TaskStatus::Review, "current");
}

fn pr_open_retries_http_499_pr_views_and_stops_at_the_existing_attempt_ceiling(sandbox: &Path) {
    let (fx, host) = fx_host(sandbox);
    fx.script_pr_views(&["HTTP 499: 499 (https://api.github.com/graphql)", "success"]);
    let opened = open_ok(&fx, &host);
    assert_eq!(opened["pr_created"], true);
    assert_eq!(
        fx.forge_calls(),
        ["pr list", "pr create", "pr view", "pr view"]
    );
    assert_eq!(fx.pr_view_reads(), 2);
    let (fx, host) = fx_host(sandbox);
    fx.script_pr_views(&["HTTP 499: 499 (https://api.github.com/graphql)"]);
    let error = action_err(
        &host,
        "pr_open",
        &fx.open_input(&fx.candidate, &fx.base_sha),
    );
    assert!(
        error
            .to_string()
            .contains("HTTP 499: 499 (https://api.github.com/graphql)"),
        "the provider diagnostic is preserved: {error}"
    );
    assert_eq!(
        error.private_vcs_failure().map(|failure| failure.class),
        Some(PrivateVcsFailureClass::TransientObservation)
    );
    assert_eq!(
        fx.forge_calls(),
        ["pr list", "pr create"]
            .into_iter()
            .chain(["pr view"].repeat(3))
            .collect::<Vec<_>>()
    );
    assert_eq!(fx.pr_view_reads(), 3, "the existing three-attempt bound");
}

fn pr_lookup_retry_classification_preserves_refusals_and_nonmatching_tokens(sandbox: &Path) {
    let fx = Fixture::new(sandbox);
    let input = json!({"pr": "42", "workspace_path": path_str(&fx.repo)});
    for message in [
        "HTTP 400: Bad Request",
        "HTTP 401: Unauthorized",
        "HTTP 403: Forbidden",
        "HTTP 404: Not Found",
        "HTTP 409: Conflict",
        "HTTP 410: Gone",
        "HTTP 422: Unprocessable Entity",
        "HTTP 429: Too Many Requests",
        "bad credentials",
        "permission denied",
        "not accessible by integration",
        "authentication required",
        "SAML authorization required",
        "rate limit exceeded",
        "HTTP 418: I'm a teapot",
        "HTTP 403: Resource not accessible by integration",
        "HTTP 4990: Not a 499 status token",
        "https://api.github.com/graphql?status=499",
        "Head sha can't be blank",
    ] {
        fx.script_pr_views(&[message]);
        let error = run_private_vcs_operation(&orbit_common::Env::capture(), "pr.status", &input)
            .unwrap_err();
        let failure = error.private_vcs_failure().unwrap();
        let expected = if message.starts_with("HTTP 401") || message == "bad credentials" {
            PrivateVcsFailureClass::Credential
        } else if message.contains("Resource not accessible") {
            PrivateVcsFailureClass::Permission
        } else {
            PrivateVcsFailureClass::Other
        };
        assert_eq!(failure.class, expected, "{message}");
        assert_eq!(fx.pr_view_reads(), 1, "{message}: no retry");
    }
    fx.script_pr_views(&["HTTP 499: Bad credentials"]);
    let error =
        run_private_vcs_operation(&orbit_common::Env::capture(), "pr.status", &input).unwrap_err();
    let failure = error.private_vcs_failure().unwrap();
    assert_eq!(failure.class, PrivateVcsFailureClass::Transient);
    assert_eq!(fx.pr_view_reads(), 3);
    fx.script_pr_views(&["invalid_json"]);
    let error =
        run_private_vcs_operation(&orbit_common::Env::capture(), "pr.status", &input).unwrap_err();
    assert!(matches!(&error, OrbitError::Execution(_)));
    assert!(error.private_vcs_failure().is_none());
    assert_eq!(fx.pr_view_reads(), 1, "an Orbit refusal is never retried");
    fx.script_merges(&["http_499"]);
    let error = run_private_vcs_operation(
        &orbit_common::Env::capture(),
        "pr.merge",
        &json!({
            "pr": "42",
            "workspace_path": path_str(&fx.repo),
            "reviewed_head_sha": fx.candidate,
            "commit_title": "fix: land the candidate [T1] (#42)",
            "commit_message": "Orbit-Task: T1",
        }),
    )
    .unwrap_err();
    assert!(error.to_string().contains("HTTP 499"));
    assert_eq!(fx.merge_requests().len(), 1, "merge is not retried");
    fx.script_pr_close_failure("HTTP 499: 499 (https://api.github.com/graphql)");
    let error = run_private_vcs_operation(
        &orbit_common::Env::capture(),
        "pr.close",
        &json!({
            "pr": "42",
            "comment": "superseded",
            "workspace_path": path_str(&fx.repo),
        }),
    )
    .unwrap_err();
    assert!(error.to_string().contains("HTTP 499"));
    assert_eq!(
        fx.forge_calls()
            .into_iter()
            .filter(|call| call == "pr close")
            .count(),
        1
    );
}

fn pr_open_stops_transient_creation_at_the_attempt_ceiling_in_the_create_phase(sandbox: &Path) {
    let (fx, host) = fx_host(sandbox);
    fx.script_creates(&["gateway"]);
    let error = action_err(
        &host,
        "pr_open",
        &fx.open_input(&fx.candidate, &fx.base_sha),
    );
    assert_eq!(fx.forge_calls(), ["pr list", "pr create"].repeat(3));
    assert!(fx.forge_lines("created-prs").is_empty());
    assert_create_failure(&host, &error, "HTTP 502: 502 Bad Gateway");
}

fn pr_open_permanent_create_failures_never_retry_or_look_up_again(sandbox: &Path) {
    for (outcome, diagnostic) in rows_by_name! {
        "auth" => ("Resource not accessible by integration (HTTP 403)");
        "unknown_head" => ("Head sha can't be blank");
        "no_commits" => ("No commits between agent-main and orbit/landing-candidate");
        "body_too_long" => ("Body is too long (maximum is 65536 characters)");
        "rate_limit" => ("API rate limit exceeded (HTTP 403)")
    } {
        let (fx, host) = fx_host(sandbox);
        fx.script_creates(&[outcome, "success"]);
        let error = action_err(
            &host,
            "pr_open",
            &fx.open_input(&fx.candidate, &fx.base_sha),
        );
        assert_eq!(fx.forge_calls(), ["pr list", "pr create"], "{outcome}");
        assert!(fx.forge_lines("created-prs").is_empty(), "{outcome}");
        // A permission refusal is typed and names the permissions Orbit needs.
        let reported = if outcome == "auth" {
            format!(
                "{}: {diagnostic}",
                orbit_tools::github_auth::permission::permission_failure_hint()
            )
        } else {
            diagnostic.to_string()
        };
        assert_create_failure(&host, &error, &reported);
        if outcome == "auth" {
            assert_eq!(
                error.private_vcs_failure().map(|failure| failure.class),
                Some(PrivateVcsFailureClass::Permission)
            );
        }
    }
}

fn assert_failure_comment(message: &str) {
    assert!(!message.contains('\n'), "{message}");
    assert!(!message.contains("```"), "{message}");
    assert!(
        message.contains("orbit run show ") && message.contains("--json"),
        "{message}"
    );
    assert!(
        !message
            .split(|c: char| !c.is_ascii_hexdigit())
            .any(|word| word.len() == 40),
        "{message}"
    );
}

fn failure_comments_keep_diagnostics_in_the_run(sandbox: &Path) {
    for (step, code, diagnostic, expected) in [
        (
            "landing_review_gate_settle",
            "review_gate_blocked",
            "review_gate_blocked: verdict reject",
            "landing_review_failure",
        ),
        (
            "complete_pr",
            "pipeline_step_failed",
            "merge refused: detailed diagnostic",
            "review_completion_failure",
        ),
    ] {
        let (fx, host) = fx_host(sandbox);
        host.set_status(TASK_ID, TaskStatus::Review);
        host.publish_pr(TASK_ID);
        let output = failure_handoff_ok(&fx, &host, step, code, diagnostic);
        assert_eq!(output["decision"], expected);
        assert_eq!(output["failed_step_id"], step);
        assert_eq!(output["handoff_run_id"], RUN_ID);
        assert_eq!(output["pr_number"], PR_NUMBER);
        assert_eq!(host.status(TASK_ID), TaskStatus::Review);
        assert_failure_comment(&host.comments(TASK_ID).last().unwrap().message);
    }
    let (fx, host) = fx_host(sandbox);
    let git_dir = fx.git(&["rev-parse", "--absolute-git-dir"]);
    fs::create_dir_all(Path::new(&git_dir).join("rebase-merge")).unwrap();
    let output = failure_handoff_ok(
        &fx,
        &host,
        "sync_base",
        "pipeline_step_failed",
        "foreign diagnostic",
    );
    assert_eq!(output["decision"], "foreign_rebase_refused");
    assert_eq!(output["workspace_path"], fx.repo.to_string_lossy().as_ref());
    assert_failure_comment(&host.comments(TASK_ID).last().unwrap().message);
}

fn conflict_handoff_keeps_structured_conflict_details(sandbox: &Path) {
    let (fx, host) = fx_host(sandbox);
    let path = " 東京.rs ";
    let candidate = fx.commit(path, "candidate\n");
    fx.commit_on_base(path, "base\n");
    let base = fx.git(&["rev-parse", BASE]);
    let rebase = crate::git_test_support::command()
        .current_dir(&fx.repo)
        .args(["rebase", BASE])
        .output()
        .unwrap();
    assert!(!rebase.status.success());
    let mut input = failure_input(&fx, "sync_base", "pipeline_step_failed", "rebase stopped");
    input["job_input"]["base_branch"] = json!(BASE);
    input["job_input"]["base_sync"] = json!("local");
    input["pipeline"]["prepare_branch"] =
        json!({"head": BRANCH, "head_sha": candidate, "base_sha": base});
    let output = action_ok(&host, "pr_failure_handoff", &input);
    assert_eq!(output["conflicting_paths"], json!([path]));
    assert_eq!(output["failed_step_id"], "sync_base");
    assert_eq!(output["handoff_run_id"], RUN_ID);
    let (_, _, note, decision) = locked(&host.status_events).last().cloned().unwrap();
    assert!(note.unwrap().contains(path));
    assert_eq!(
        decision,
        Some(orbit_types::task::TaskDecision::RunTransition {
            run_id: RUN_ID.to_string(),
            failure: None,
        })
    );
    let comment = host.comments(TASK_ID).last().unwrap().message.clone();
    assert_failure_comment(&comment);
    assert!(comment.contains("merge conflict"));
}

fn assert_create_failure(host: &DeliveryHost, error: &OrbitError, diagnostic: &str) {
    let expected = format!("private automation VCS PR create failed: {diagnostic}");
    assert_eq!(error.to_string(), format!("execution failed: {expected}"));
    let comments = host.comments(TASK_ID);
    assert_eq!(comments.len(), 1);
    assert_failure_comment(&comments[0].message);
    assert_eq!(host.status(TASK_ID), TaskStatus::InProgress);
}

fn passing_checks_merge_the_reviewed_candidate_and_record_its_delivery(sandbox: &Path) {
    let (fx, host) = fx_host(sandbox);
    fx.script_checks(&["pending", "success"]);
    let opened = open_ok(&fx, &host);
    assert_eq!(opened["pr_created"], true);
    assert_eq!(opened["pr_number"], PR_NUMBER);
    assert_eq!(fx.forge_state("pr-head").as_deref(), Some(BRANCH));
    assert_eq!(fx.forge_state("pr-base").as_deref(), Some(BASE));
    // `pr_promote` hands the bundle to review before completion runs.
    host.set_status(TASK_ID, TaskStatus::Review);
    let completed = action_ok(&host, "pr_complete", &fx.complete_input());
    let merge = &completed["merge"];
    assert_eq!(merge["merged"], true);
    assert!(merge["waited_seconds"].as_u64().unwrap() > 0);
    assert_eq!(fx.merge_requests(), squash(&fx.candidate));
    assert!(fx.status_reads() >= 3);
    let landed = fx.remote_tip(BASE);
    assert_ne!(landed, fx.base_sha, "the remote base advanced");
    assert_eq!(merge["landed_commit"], landed.as_str());
    assert_eq!(merge["managed_merge"], true);
    assert_eq!(merge["delivery_evidence"]["merge_commit"], landed.as_str());
    assert_eq!(
        merge["delivery_evidence"]["head_sha"],
        fx.candidate.as_str()
    );
    let landings = host.landings();
    assert_eq!(landings.len(), 1, "one review landing is recorded");
    let landing = &landings[0];
    assert_eq!(landing.run_id, RUN_ID);
    assert_eq!(landing.task_ids, vec![TASK_ID.to_string()]);
    assert_eq!(landing.pr_number, PR_NUMBER);
    assert_eq!(landing.base, BASE);
    assert_eq!(landing.reviewed_head_sha, fx.candidate);
    assert!(landing.managed_merge);
    assert_eq!(landing.landed_commit.as_deref(), Some(landed.as_str()));
    // The recorded landing is what Core checks coverage against: the reviewed tree, squashed onto the reviewed base.
    review_gate::fetch_landed_commit(&orbit_common::Env::capture(), &fx.repo, &landed).unwrap();
    let landed_revision =
        review_gate::revision(&orbit_common::Env::capture(), &fx.repo, &landed).unwrap();
    let candidate_revision =
        review_gate::revision(&orbit_common::Env::capture(), &fx.repo, &fx.candidate).unwrap();
    let base_revision =
        review_gate::revision(&orbit_common::Env::capture(), &fx.repo, &fx.base_sha).unwrap();
    assert_eq!(landed_revision.tree, candidate_revision.tree);
    let facts = review_gate::landed_candidate_facts(
        &orbit_common::Env::capture(),
        &fx.repo,
        &landed_revision,
        &fx.candidate,
        &base_revision.tree,
        1,
    )
    .unwrap();
    assert_eq!(facts.base_at_landing, base_revision);
    assert!(!facts.is_candidate_commit);
    assert_eq!((facts.parents, facts.span_commits), (1, 1));
    assert_eq!(completed["completed_task_ids"], json!([TASK_ID]));
    assert_eq!(host.status(TASK_ID), TaskStatus::Done);
    let notes = host.completion_notes();
    assert_eq!(notes.len(), 1, "one guarded review -> done transition");
    assert!(
        notes[0].contains(&landed),
        "the done transition names the merge commit that permitted it: {}",
        notes[0]
    );
}

/// [ORB-14849] A before-landing review runs on the open PR.
fn a_before_landing_fix_lands_under_its_lease_and_an_unreviewed_head_never_merges(sandbox: &Path) {
    let (fx, host) = fx_host(sandbox);
    // The PR opens before any review settles.
    action_ok(&host, "pr_open", &fx.open_input("", ""));
    host.set_status(TASK_ID, TaskStatus::Review);
    fx.write_repo("src/feature.txt", "reviewed and fixed\n");
    fx.git(&["commit", "-am", "review: fix the change"]);
    let fix = fx.head();
    let push = |lease: &str| {
        action(
            &host,
            "git_push",
            &json!({
                "workspace_path": fx.repo,
                "job_run_id": RUN_ID,
                "completed_task_ids": [TASK_ID],
                "branch": BRANCH,
                "lease_remote_sha": lease,
            }),
        )
    };
    let lost = push(&fix).unwrap_err();
    assert!(lost.to_string().contains("push_lease_lost"), "{lost}");
    assert_eq!(fx.remote_tip(BRANCH), fx.candidate);
    let pushed = push(&fx.candidate).unwrap();
    assert_eq!(pushed["remote_sha_before"], fx.candidate.as_str());
    assert_eq!(fx.remote_tip(BRANCH), fix);
    // The shipped pipeline's pins: no before-PR review, the before-landing one, and `push`'s published head.
    let mut input = fx.complete_input();
    input["reviewed_head_sha"] = json!("");
    input["landing_reviewed_head_sha"] = json!(fix);
    let completed = action_ok(&host, "pr_complete", &input);
    assert_eq!(completed["merge"]["merged"], true);
    assert_eq!(fx.merge_requests(), squash(&fix));
    assert_eq!(host.landings()[0].reviewed_head_sha, fix);
    assert_eq!(host.status(TASK_ID), TaskStatus::Done);
    // A head pushed after the review settled is never merged.
    let (fx, host) = fx_host(sandbox);
    action_ok(&host, "pr_open", &fx.open_input("", ""));
    host.set_status(TASK_ID, TaskStatus::Review);
    fx.commit("src/later.txt", "pushed after the review\n");
    let mut input = fx.complete_input();
    input["reviewed_head_sha"] = json!("");
    input["landing_reviewed_head_sha"] = json!(fx.candidate);
    let refused = action_err(&host, "pr_complete", &input);
    assert!(refused.to_string().contains(&fx.candidate));
    assert_no_merge_or_landing(&fx, &host, TaskStatus::Review, "unreviewed");
}

fn assert_lease_lost(fx: &Fixture, host: &DeliveryHost, pipeline: &str, started: TaskStatus) {
    let error = run_shipped_landing_push(fx, host, pipeline).unwrap_err();
    assert!(error.contains("push_lease_lost"), "{pipeline}: {error}");
    assert!(
        !error.contains("review_repair_after_merge"),
        "{pipeline}: {error}"
    );
    assert!(remote_ref(fx, &format!("refs/heads/orbit-evidence/{BRANCH}")).is_none());
    assert_eq!(host.status(TASK_ID), started);
}

fn a_merged_lease_preserves_the_review_repair_and_any_other_move_loses_the_lease(sandbox: &Path) {
    for pipeline in ["task_pr_pipeline.yaml", "task_claimed_pr_pipeline.yaml"] {
        for (method, delete_branch) in [
            ("squash", true),
            ("merge", true),
            ("squash", false),
            ("merge", false),
        ] {
            let fx = Fixture::new(sandbox);
            let lease = fx.candidate.clone();
            let first = commit_local(&fx, "src/repair-a.txt", "repair a\n");
            let second = commit_local(&fx, "src/repair-b.txt", "repair b\n");
            merge_remote_head(&fx, &lease, method);
            if delete_branch {
                delete_remote_branch(&fx, BRANCH);
            }
            let host = landing_host(&fx, pipeline);
            let error = run_shipped_landing_push(&fx, &host, pipeline).unwrap_err();
            assert!(error.contains("review_repair_after_merge:"));
            assert!(!error.contains("push_lease_lost"));
            assert!(error.contains(&format!("pull request #{PR_NUMBER}")));
            assert!(error.contains(&first), "{pipeline} {method}: {error}");
            assert!(error.contains(&second), "{pipeline} {method}: {error}");
            let evidence = format!("refs/heads/orbit-evidence/{BRANCH}");
            assert!(error.contains(&evidence), "{pipeline} {method}: {error}");
            assert_eq!(remote_ref(&fx, &evidence).as_deref(), Some(second.as_str()));
            assert_eq!(
                remote_ref(&fx, &format!("refs/heads/{BRANCH}")).as_deref(),
                (!delete_branch).then_some(lease.as_str())
            );
            assert_eq!(host.status(TASK_ID), TaskStatus::Blocked);
            let comments = host.comments(TASK_ID);
            assert_eq!(
                comments.len(),
                1,
                "{pipeline} {method}: one handoff comment"
            );
            assert_failure_comment(&comments[0].message);
            assert!(comments[0].message.contains("merged"));
        }
        let fx = Fixture::new(sandbox);
        let _repair = commit_local(&fx, "src/repair-a.txt", "repair a\n");
        open_pr_files(&fx);
        advance_remote_branch(&fx, BRANCH);
        let host = landing_host(&fx, pipeline);
        let started = host.status(TASK_ID);
        assert_lease_lost(&fx, &host, pipeline, started);
        let fx = Fixture::new(sandbox);
        let lease = fx.candidate.clone();
        let _repair = commit_local(&fx, "src/repair-a.txt", "repair a\n");
        let moved = advance_remote_branch(&fx, BRANCH);
        assert_ne!(moved, lease);
        merge_remote_head(&fx, &moved, "squash");
        delete_remote_branch(&fx, BRANCH);
        let host = landing_host(&fx, pipeline);
        let started = host.status(TASK_ID);
        assert_lease_lost(&fx, &host, pipeline, started);
    }
}

fn landing_host(fx: &Fixture, pipeline: &str) -> DeliveryHost {
    let status = if pipeline.contains("claimed") {
        TaskStatus::InProgress
    } else {
        TaskStatus::Review
    };
    let host = DeliveryHost::new(&fx.repo, status);
    host.publish_pr(TASK_ID);
    host
}

fn asset_text(dir: &str, file: &str) -> String {
    fs::read_to_string(workspace_root().join(dir).join(file)).unwrap()
}

fn activity_catalog(names: &[&str]) -> V2ActivityCatalog {
    let mut catalog = V2ActivityCatalog::new();
    for name in names {
        let yaml = asset_text(
            "crates/orbit-core/assets/activities",
            &format!("{name}.yaml"),
        );
        let asset = load_activity_asset(&yaml).unwrap();
        catalog.insert(asset.name, asset.spec);
    }
    catalog
}

fn shipped_job(pipeline: &str) -> JobV2 {
    let text = asset_text("crates/orbit-core/assets/jobs", pipeline);
    load_job_asset(&text).unwrap().spec
}

fn stub_step(id: &str) -> Value {
    json!({"id": id, "spec": {"type": "deterministic", "action": format!("test_stub_{id}"), "config": {}}})
}

fn run_job(host: &DeliveryHost, job: &JobV2) -> Result<(), String> {
    let audit = tempfile::tempdir().unwrap();
    let (writer, _, _) = build_writer_and_sinks(audit.path(), RUN_ID);
    match execute_job_with_resume(
        job,
        json!({"task_ids": [TASK_ID], "base_sync": "local"}),
        RUN_ID,
        writer,
        host,
        None,
    ) {
        Ok(outcome) if outcome.success => Ok(()),
        Ok(outcome) => Err(outcome.message.unwrap_or_default()),
        Err(error) => Err(error.to_string()),
    }
}

/// The shipped pipeline's real `landing_push` step, with the stubs its templates read, and that pipeline's real failure activity.
fn run_shipped_landing_push(
    fx: &Fixture,
    host: &DeliveryHost,
    pipeline: &str,
) -> Result<(), String> {
    host.script_all(&rows_by_name! {
        "test_stub_worktree" => (json!({"job_run_id": RUN_ID, "workspace_path": fx.repo, "base_sha": fx.base_sha}));
        "test_stub_sync_base" => (json!({
            "head": BRANCH, "base": BASE, "base_ref": BASE,
            "base_sha": fx.base_sha, "rewritten": false,
        }));
        "test_stub_push" => (json!({"branch": BRANCH, "local_sha": fx.candidate, "phase": "push", "decision": "reused_current"}));
        "test_stub_pr_open" => (json!({"pr_number": PR_NUMBER}));
        "test_stub_landing_review_gate_settle" => (json!({
            "reviewer_fixed": true, "owed_hosted_checks": [],
        }));
        "test_stub_implement_one" => (json!({"summary": "implemented"}))
    });
    let shipped = shipped_job(pipeline);
    let mut landing = shipped
        .steps
        .iter()
        .find(|step| step.id == "landing_push")
        .cloned()
        .unwrap_or_else(|| panic!("{pipeline} has no landing_push"));
    landing.recovery_activity = None;
    let steps: Vec<_> = "worktree sync_base push pr_open landing_review_gate_settle implement_one"
        .split_whitespace()
        .map(stub_step)
        .collect();
    let mut job = job_asset(Value::Array(steps));
    job.steps.push(landing);
    job.failure_activity = shipped.failure_activity.clone();
    let catalog = activity_catalog(&["git_push", "pr_failure_handoff", "claim_candidate_carry"]);
    resolve_job_catalog_refs_for_execution(&mut job, &catalog).unwrap();
    run_job(host, &job)
}

fn pr_open_preserves_provider_number_representations(sandbox: &Path) {
    for reuse in [false, true] {
        for (number, expected) in [
            (json!(42), "42"),
            (json!(-1), "-1"),
            (json!("0042"), "0042"),
            (json!(u64::MAX), "18446744073709551615"),
        ] {
            let (fx, host) = fx_host(sandbox);
            let input = fx.open_input(&fx.candidate, &fx.base_sha);
            if reuse {
                action_ok(&host, "pr_open", &input);
            }
            fx.write_forge("pr-number-json", number.to_string());
            let opened = action(&host, "pr_open", &input);
            if reuse && expected == "-1" {
                let error = opened.unwrap_err();
                assert!(
                    matches!(error, OrbitError::InvalidInput(ref message) if message.contains("invalid private automation VCS PR selector '-1'"))
                );
                continue;
            }
            let opened = opened.unwrap();
            assert_eq!(opened["pr_number"], expected);
            assert_eq!(opened["pr_reused"], reuse);
        }
    }
}

/// [ORB-16342] A draft pull request stops completion before any merge request, even when GitHub reports `BLOCKED` or `UNKNOWN` instead of `DRAFT`.
#[test]
#[allow(clippy::print_stderr)] // Name the draft or ready case in isolated child failure output.
fn a_draft_pull_request_stops_completion_before_any_merge_request() {
    isolated(
        "a_draft_pull_request_stops_completion_before_any_merge_request",
        a_draft_pull_request_stops_completion_before_any_merge_request_scenario,
    );
}

#[allow(clippy::print_stderr)]
fn a_draft_pull_request_stops_completion_before_any_merge_request_scenario(sandbox: &Path) {
    for merge_state in ["BLOCKED", "UNKNOWN"] {
        eprintln!("scenario: draft {merge_state}");
        let (fx, host) = fx_host(sandbox);
        fx.script_checks(&["success"]);
        fx.write_forge("draft-merge-state", merge_state);
        action(
            &host,
            "pr_open",
            &fx.open_input(&fx.candidate, &fx.base_sha),
        )
        .unwrap_or_else(|error| panic!("{merge_state}: open: {error}"));
        host.set_status(TASK_ID, TaskStatus::Review);
        let mut input = fx.complete_input();
        input["max_wait_seconds"] = json!(0);
        let error = action_err(&host, "pr_complete", &input);
        let error = error.to_string();
        assert!(error.contains("still a draft"), "{merge_state}: {error}");
        assert!(
            !error.contains("could not request"),
            "{merge_state}: {error}"
        );
        assert_eq!(fx.status_reads(), 1, "{merge_state}: first read");
        assert_nothing_landed(&fx, &host, TaskStatus::Review, merge_state);
    }
    eprintln!("scenario: ready");
    let (fx, host) = fx_host(sandbox);
    fx.script_checks(&["success"]);
    open_review(&fx, &host);
    let completed = action_ok(&host, "pr_complete", &fx.complete_input());
    assert_eq!(completed["merge"]["merged"], true);
    assert_landed_exactly(&fx, &host, &fx.candidate, "ready");
}

fn a_failed_or_blocked_check_never_merges_and_the_task_stays_in_review(sandbox: &Path) {
    for (case, checks, refusal) in rows_by_name! {
        "failed required check" => (&["failure"][..], "status check 'test' failed");
        "pending checks that then fail" => (&["pending", "failure"][..], "status check 'test' failed");
        "required review outstanding" => (&["review_required"][..], "REVIEW_REQUIRED")
    } {
        let (fx, host) = fx_host(sandbox);
        fx.script_checks(checks);
        action(
            &host,
            "pr_open",
            &fx.open_input(&fx.candidate, &fx.base_sha),
        )
        .unwrap_or_else(|error| panic!("{case}: open: {error}"));
        host.set_status(TASK_ID, TaskStatus::Review);
        let error = action_err(&host, "pr_complete", &fx.complete_input());
        assert!(error.to_string().contains(refusal), "{case}: {error}");
        assert_eq!(fx.status_reads(), checks.len(), "{case}");
        assert_nothing_landed(&fx, &host, TaskStatus::Review, case);
        assert!(host.completion_notes().is_empty(), "{case}");
    }
}

/// [ORB-16339] Completion without auto-fix reads a freshly pushed head as BLOCKED before the provider has queued any check.
fn required_checks_the_head_has_not_reported_are_awaited_before_completion(sandbox: &Path) {
    for (case, checks, policy, max_wait, reads, refusal) in rows_by_name! {
        "appears" => (&["unreported", "unreported", "success"][..], true, 30, 4, None);
        "never" => (&["unreported"][..], true, 10, 2, Some("timed out after 10s"));
        "unreadable" => (
            &["unreported"][..], false, 60, 5,
            Some("required reviews or checks are not satisfied")
        );
        // [ORB-30362] A null rollup is a new head with no check yet: it waits like an empty one.
        "null appears" => (
            &["unreported_null", "unreported_null", "success"][..], true, 30, 4, None
        );
        "null never" => (&["unreported_null"][..], true, 10, 2, Some("timed out after 10s"));
        // A rollup that is neither a list nor null still refuses as unreadable.
        "malformed rollup" => (
            &["malformed_rollup"][..], true, 30, 1,
            Some("status check rollup is unreadable")
        )
    } {
        let (fx, host) = fx_host(sandbox);
        open_for_completion(&fx, &host);
        fx.script_checks(checks);
        if policy {
            fx.write_forge("gates", "test");
        }
        let mut input = fx.complete_input();
        input["max_wait_seconds"] = json!(max_wait);
        let result = action(&host, "pr_complete", &input);
        assert_eq!(fx.status_reads(), reads, "{case}: {result:?}");
        match refusal {
            None => {
                let completed = result.unwrap_or_else(|error| panic!("{case}: {error}"));
                assert_eq!(completed["merge"]["waited_seconds"], 10, "{case}");
                assert_landed_exactly(&fx, &host, &fx.candidate, case);
            }
            Some(refusal) => {
                let error = result.expect_err(case).to_string();
                assert!(error.contains(refusal), "{case}: {error}");
                if case == "never" {
                    assert!(
                        error.contains("required checks the head has not reported: test"),
                        "{case}: the stop names the missing check: {error}"
                    );
                }
                assert_nothing_landed(&fx, &host, TaskStatus::Review, case);
            }
        }
    }
}

/// [ORB-22486] A BLOCKED head whose only running check is not required by
/// readable policy stops at once; the rollup-only wait is owner landing only
/// and never arms auto-merge, pinned or not.
fn a_running_non_required_check_stops_blocked_completion_without_auto_merge(sandbox: &Path) {
    use orbit_types::workflow::DeliveryRefusal;
    for pinned in [true, false] {
        let case = if pinned { "pinned" } else { "unpinned" };
        let (fx, host) = fx_host(sandbox);
        open_for_completion(&fx, &host);
        fx.script_checks(&["optional_pending"]);
        fx.write_forge("gates", "test");
        let mut input = fx.complete_input();
        if !pinned {
            input.as_object_mut().unwrap().remove("published_head_sha");
            input.as_object_mut().unwrap().remove("reviewed_head_sha");
        }
        let error = action_err(&host, "pr_complete", &input);
        assert!(
            matches!(
                error,
                OrbitError::DeliveryRefused {
                    refusal: DeliveryRefusal::RequirementsUnsatisfied,
                    ..
                }
            ),
            "{case}: stops as delivery_requirements_unsatisfied: {error}"
        );
        assert_eq!(fx.status_reads(), 1, "{case}: stops on the first read");
        assert_nothing_landed(&fx, &host, TaskStatus::Review, case);
    }
}

// Batch merge of the checked head [ORB-15701]
fn batch_merge_input(fx: &Fixture) -> Value {
    json!({
        "job_run_id": RUN_ID,
        "strategy": "pr_merge",
        "base": BASE,
        "workspace_path": fx.repo,
    })
}

/// Open the candidate's pull request, promote it into review, and approve it, as the pipeline leaves a batch before `git_merge` runs.
fn approve_batch(fx: &Fixture, host: &DeliveryHost) {
    let mut input = fx.open_input(&fx.candidate, &fx.base_sha);
    let opened = action_ok(host, "pr_open", &input);
    input["pr_number"] = opened["pr_number"].clone();
    input["pr_url"] = opened["pr_url"].clone();
    action_ok(host, "pr_promote", &input);
    locked(&host.tasks).get_mut(TASK_ID).unwrap().pr_status = Some("APPROVED".into());
}

fn active_linear_history_blocks_merge_only_repositories(sandbox: &Path) {
    let (fx, host) = fx_host(sandbox);
    approve_batch(&fx, &host);
    fx.write_forge("merge-only", "");
    fx.write_forge("required-rules", r#"[{"type":"required_linear_history"}]"#);
    let capabilities = orbit_engine::run_private_vcs_operation(
        &orbit_common::Env::capture(),
        "pr.merge_capabilities",
        &json!({"workspace_path":fx.repo,"pr":"https://github.com/orbit/test/pull/42"}),
    )
    .unwrap();
    assert_eq!(capabilities["repository"]["requires_linear_history"], true);
    let error = action_err(&host, "git_merge", &batch_merge_input(&fx));
    assert!(
        error.to_string().contains("requires_linear_history=true"),
        "{error}"
    );
    assert!(fx.merge_requests().is_empty());
}

fn private_vcs_reads_reject_unsafe_selectors_and_incomplete_answers(sandbox: &Path) {
    let (fx, _host) = fx_host(sandbox);
    let env = orbit_common::Env::capture();
    let run =
        |operation, input: Value| orbit_engine::run_private_vcs_operation(&env, operation, &input);
    for operation in [
        "pr.view",
        "pr.status",
        "pr.merge_capabilities",
        "pr.required_checks",
    ] {
        for pr in [
            "--repo=x/github.com/a/b/pull/1",
            "https://evil.test/github.com/a/b/pull/1",
            " 42",
            "https://github.com/a/b/pull/1?x/2",
            "https://github.com/a/b/pull/1#x/2",
            "https://github.com/a/b/c/pull/1",
        ] {
            let error = run(operation, json!({"workspace_path":fx.repo,"pr":pr})).unwrap_err();
            assert!(
                matches!(error, OrbitError::InvalidInput(_)),
                "{operation} {pr}: {error}"
            );
        }
    }
    for draft in [None, Some(Value::Null), Some(json!("false"))] {
        let mut view = json!({"state":"OPEN","headRefOid":fx.candidate});
        if let Some(value) = draft {
            view["isDraft"] = value;
        }
        fx.write_forge("retrigger-view", view.to_string());
        let error = run(
            "pr.retrigger_checks",
            json!({"workspace_path":fx.repo,"pr":"42","head_sha":fx.candidate}),
        )
        .unwrap_err();
        assert!(error.to_string().contains("isDraft"), "{error}");
    }
    let dir = fx.forge.join("commit-ci").join(&fx.candidate);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("run_id"), "1").unwrap();
    fs::write(dir.join("jobs.json"), r#"{"total_count":1,"jobs":[]}"#).unwrap();
    for (count, expected) in [(2, "commit runs"), (1, "commit jobs")] {
        fs::write(
            dir.join("runs.json"),
            json!({"total_count":count,"workflow_runs":[{"id":1}]}).to_string(),
        )
        .unwrap();
        let error = run(
            "ci.commit_jobs",
            json!({"workspace_path":fx.repo,"commit":fx.candidate}),
        )
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains(&format!("{expected} were incomplete")),
            "{error}"
        );
    }
}

fn a_pr_merge_batch_lands_the_checked_head_at_its_pin(sandbox: &Path) {
    let (fx, host) = fx_host(sandbox);
    approve_batch(&fx, &host);
    let merged = action_ok(&host, "git_merge", &batch_merge_input(&fx));
    assert_eq!(merged, json!({"merged": true, "strategy": "squash"}));
    assert_eq!(fx.merge_requests(), squash(&fx.candidate));
    assert_ne!(fx.remote_tip(BASE), fx.base_sha, "the remote base advanced");
    assert_eq!(host.status(TASK_ID), TaskStatus::Done);
}

/// A batch merge passes the same required-check gate as completion first:
/// with no policy and a check still running, no merge is sent.
fn a_pr_merge_batch_waits_for_the_required_check_gate(sandbox: &Path) {
    let (fx, host) = fx_host(sandbox);
    approve_batch(&fx, &host);
    fx.script_checks(&["policy"]);
    fx.write_forge(
        "policy-rollups",
        r#"{"__typename":"CheckRun","name":"ci","status":"IN_PROGRESS","conclusion":"","isRequired":false}"#,
    );
    fx.write_forge("policy-merge-state", "CLEAN");
    let error = action_err(&host, "git_merge", &batch_merge_input(&fx));
    assert!(
        error
            .to_string()
            .contains("still has required checks pending"),
        "{error}"
    );
    assert!(fx.merge_requests().is_empty(), "no merge was sent");
    assert_eq!(fx.remote_tip(BASE), fx.base_sha);
    assert_eq!(host.status(TASK_ID), TaskStatus::Review);
}

fn a_pr_merge_batch_refuses_a_head_that_moved_after_its_freshness_check(sandbox: &Path) {
    let (fx, host) = fx_host(sandbox);
    approve_batch(&fx, &host);
    // Lands after the freshness check, while the merge strategy resolves.
    fx.write_forge("push-before-merge", "");
    action_err(&host, "git_merge", &batch_merge_input(&fx));
    assert_ne!(fx.remote_tip(BRANCH), fx.candidate);
    assert_eq!(fx.merge_requests(), squash(&fx.candidate));
    assert_eq!(fx.remote_tip(BASE), fx.base_sha);
    assert!(fx.forge_state("merged").is_none(), "the PR stays open");
    assert_eq!(host.status(TASK_ID), TaskStatus::Review);
}

/// The batch's last base read: one lost to transport or quota holds as an
/// unavailable observation, a refused one stays stale. Neither sends a merge.
fn a_pr_merge_batch_tells_a_lost_base_read_from_a_changed_base(sandbox: &Path) {
    let lost = configured_gate::LOST_BASE_READS
        .map(|(case, needle, _)| (case, needle, DeliveryRefusal::ForgeObservationUnavailable));
    let refused = [
        ("fail_base_reread", "base could not be read again"),
        ("deny_policy_reread", "base policy could not be read again"),
        ("policy", "changed its required-check policy"),
    ]
    .map(|(case, needle)| (case, needle, DeliveryRefusal::EvidenceStale));
    for (case, needle, expected) in lost.into_iter().chain(refused) {
        let (fx, host) = fx_host(sandbox);
        approve_batch(&fx, &host);
        fx.write_forge("move-base", case);
        let error = action_err(&host, "git_merge", &batch_merge_input(&fx));
        assert!(
            matches!(&error, OrbitError::DeliveryRefused { refusal, .. } if *refusal == expected),
            "{case}: {error:?}"
        );
        let message = error.to_string();
        for needle in [needle, expected.error_code(), "no merge was sent"] {
            assert!(message.contains(needle), "{case}: {needle:?} in {message}");
        }
        assert!(fx.merge_requests().is_empty(), "{case}: no merge was sent");
        assert_eq!(fx.remote_tip(BASE), fx.base_sha, "{case}");
        assert_eq!(host.status(TASK_ID), TaskStatus::Review, "{case}");
    }
}

/// A batch merge keeps a task in review that owes a post-deploy criterion and
/// carries an unmet-criteria report, recording the hold once.
fn a_pr_merge_batch_records_the_unmet_hold_beside_an_owed_criterion(sandbox: &Path) {
    use orbit_types::workflow::{UNMET_CRITERIA_HELD_EVENT, UNMET_CRITERIA_REPORTED_EVENT};
    let (fx, host) = fx_host(sandbox);
    approve_batch(&fx, &host);
    locked(&host.owed_criteria).insert(TASK_ID.to_string(), vec![0]);
    locked(&host.history)
        .entry(TASK_ID.to_string())
        .or_default()
        .push(
            TaskHistoryEntry::new(Utc::now(), "system", UNMET_CRITERIA_REPORTED_EVENT).with_note(
                Some(
                    concat!(
                        r#"{"run_id":"impl-run","criteria":"#,
                        r#"[{"criterion":2,"status":"partial","reason":"two hosts unread"}]}"#,
                    )
                    .to_string(),
                ),
            ),
        );
    let merged = action_ok(&host, "git_merge", &batch_merge_input(&fx));
    assert_eq!(merged, json!({"merged": true, "strategy": "squash"}));
    assert_ne!(fx.remote_tip(BASE), fx.base_sha, "the remote base advanced");
    assert_eq!(host.status(TASK_ID), TaskStatus::Review);
    let held: Vec<_> = host
        .history(TASK_ID)
        .into_iter()
        .filter(|entry| entry.event == UNMET_CRITERIA_HELD_EVENT)
        .collect();
    assert_eq!(held.len(), 1, "{held:?}");
    assert!(
        held[0]
            .note
            .as_deref()
            .unwrap()
            .contains("criterion 2 partial")
    );
    let comments = host.comments(TASK_ID);
    assert_eq!(
        comments
            .iter()
            .filter(|comment| comment.message.contains("criterion 2 partial"))
            .count(),
        1,
        "{comments:?}"
    );
}

/// Opens the fixture's candidate and hands it to review, returning how many `gh` calls publication made so completion's own calls can be isolated.
fn open_for_completion(fx: &Fixture, host: &DeliveryHost) -> usize {
    action_ok(host, "pr_open", &fx.open_input(&fx.candidate, &fx.base_sha));
    host.set_status(TASK_ID, TaskStatus::Review);
    fx.forge_calls().len()
}

fn complete_with_logical_clock(host: &DeliveryHost, input: &Value) -> Res<Value> {
    with_completion_clock(|| action(host, "pr_complete", input))
}

/// Advance completion's absolute clock by logical waits, including adapter retries.
fn with_completion_clock<T>(run: impl FnOnce() -> T) -> T {
    let clock = std::rc::Rc::new(std::cell::Cell::new(1_000_000_u64));
    let now = std::rc::Rc::clone(&clock);
    let waited = std::rc::Rc::clone(&clock);
    orbit_engine::test_support::with_prerequisite_clock(
        move || {
            let current = now.get();
            now.set(current.saturating_add(1));
            current
        },
        |_, _| {},
        || {
            orbit_engine::test_support::with_vcs_retry_wait(
                move |duration| {
                    let millis = u64::try_from(duration.as_millis()).unwrap_or(u64::MAX);
                    waited.set(waited.get().saturating_add(millis));
                },
                run,
            )
        },
    )
}

fn a_base_modified_merge_refusal_retries_the_same_candidate_on_fresh_evidence(sandbox: &Path) {
    for (case, reviewed, checks) in rows_by_name! {
        "reviewed" => (true, &["success"][..]);
        "ungated but published" => (false, &["success"][..]);
        "pending on refresh" => (true, &["success", "pending", "success"][..]);
    } {
        let (fx, host) = fx_host(sandbox);
        let published = open_for_completion(&fx, &host);
        fx.script_checks(checks);
        fx.script_merges(&["base_modified"]);
        let input = if reviewed {
            fx.complete_input()
        } else {
            fx.complete_ungated_input()
        };
        let completed = complete_with_logical_clock(&host, &input)
            .unwrap_or_else(|error| panic!("{case}: {error}"));
        let condition = format!("sha={} merge_method=squash", fx.candidate);
        assert_eq!(
            fx.merge_requests(),
            vec![condition.clone(), condition],
            "{case}"
        );
        // Every read after the refusal, up to the one that permits the retry.
        let fresh_reads = checks.len().max(2) - 1;
        let check_runs_call = format!(
            "api repos/{{owner}}/{{repo}}/commits/{}/check-runs?filter=latest&per_page=100",
            fx.candidate
        );
        let mut expected: Vec<&str> = vec![
            "pr view",
            "api graphql",
            "repo view",
            "api graphql",
            MERGE_CALL,
        ];
        let mut pending_armed = false;
        for check in checks.iter().skip(1) {
            if pending_armed {
                expected.push("pr view");
                expected.push(check_runs_call.as_str());
                if *check == "pending" {
                    continue;
                }
                pending_armed = false;
            }
            expected.push("pr view");
            if *check == "pending" {
                pending_armed = true;
            } else {
                expected.push("api graphql");
            }
        }
        if checks.len() == 1 {
            expected.extend(["pr view", "api graphql"]);
        }
        expected.extend(["repo view", "api graphql", MERGE_CALL, "pr view"]);
        // Each mergeable observation reads rules and classic protection
        // immediately after the GraphQL required-check query, before repo view.
        // Each merge request first reads the base, its tip and its policy again.
        let mut with_policy = Vec::new();
        for (index, call) in expected.iter().enumerate() {
            if *call == MERGE_CALL {
                with_policy.extend([
                    "api graphql",
                    "api repos/{owner}/{repo}/rules/branches/agent-main?per_page=100",
                    "api repos/{owner}/{repo}/branches/agent-main/protection",
                ]);
            }
            with_policy.push(*call);
            if *call == "api graphql" && expected.get(index + 1) == Some(&"repo view") {
                with_policy.push("api repos/{owner}/{repo}/rules/branches/agent-main?per_page=100");
                with_policy.push("api repos/{owner}/{repo}/branches/agent-main/protection");
            }
        }
        assert_eq!(fx.forge_calls()[published..], with_policy, "{case}");
        let merge = &completed["merge"];
        let landed = fx.remote_tip(BASE);
        let concurrent = fx.remote_parent(&landed);
        assert_ne!(concurrent, fx.base_sha, "{case}: the base raced ahead");
        assert_eq!(fx.remote_parent(&concurrent), fx.base_sha, "{case}");
        assert_eq!(merge["merged"], true, "{case}");
        assert_eq!(merge["landed_commit"], landed.as_str(), "{case}");
        assert_eq!(merge["managed_merge"], true, "{case}");
        assert_eq!(merge["auto_merge_requested"], false, "{case}");
        assert_eq!(merge["waited_seconds"], 5 * fresh_reads as u64, "{case}");
        assert_eq!(
            merge["delivery_evidence"]["head_sha"],
            fx.candidate.as_str(),
            "{case}"
        );
        assert_eq!(host.status(TASK_ID), TaskStatus::Done, "{case}");
        let notes = host.completion_notes();
        assert_eq!(notes.len(), 1, "{case}");
        assert!(notes[0].contains(&landed), "{case}: {}", notes[0]);
        let landings = host.landings();
        if reviewed {
            assert_eq!(landings.len(), 1, "{case}");
            assert!(landings[0].managed_merge, "{case}");
            assert_eq!(landings[0].landed_commit.as_deref(), Some(landed.as_str()));
        } else {
            assert!(landings.is_empty(), "{case}: no review to land");
        }
    }
}

fn other_merge_refusals_fail_on_the_first_request(sandbox: &Path) {
    for (outcome, diagnostic) in rows_by_name! {
        "policy" => ("Merge commits are not allowed on this repository. (HTTP 405)");
        "queue" => ("Changes must be made through the merge queue (HTTP 405)");
        "protection" => ("At least 1 approving review is required");
        "rate_limit_403" => ("API rate limit exceeded for user ID 42. (HTTP 403)");
        "rate_limit_429" => ("API rate limit exceeded for user ID 42. (HTTP 429)");
        "auth" => ("Resource not accessible by integration (HTTP 403)");
        "head_modified" => ("Head branch was modified. Review and try the merge again. (HTTP 409)");
        "base_modified_422" => ("Base branch was modified. Review and try the merge again. (HTTP 422)");
        "mismatched_body" => (BASE_MODIFIED);
        "malformed_body" => (BASE_MODIFIED);
        "trailing_stderr" => ("retried after a proxy reset");
        "transport_timeout" => ("Client.Timeout exceeded");
        "server_error_mixed_auth" => ("Bad credentials");
        "server_error_malformed" => ("Server Error (HTTP 502)");
        "server_error_mismatched" => ("Server Error (HTTP 502)");
        "server_error_contradictory" => ("Server Error (HTTP 502)");
        "server_error_trailing" => ("HTTP 403");
        "server_error_wrong_status" => ("HTTP 502");
        "server_error_auth_detail" => ("HTTP 502");
        "decode_html" => ("unexpected end of JSON input");
        "decode_trailing" => ("unexpected end of JSON input");
        "invalid_success" => ("invalid JSON");
        "unconfirmed_success" => ("did not confirm a synchronous merge")
    } {
        let (fx, host) = fx_host(sandbox);
        open_for_completion(&fx, &host);
        fx.script_merges(&[outcome]);
        let error = action_err(&host, "pr_complete", &fx.complete_input());
        let message = error.to_string();
        assert!(
            message.contains("could not request squash merge"),
            "{outcome}: {message}"
        );
        assert!(message.contains(diagnostic), "{outcome}: {message}");
        assert_eq!(fx.merge_requests().len(), 1, "{outcome}: no retry");
        assert_eq!(fx.status_reads(), 1, "{outcome}: no refresh read");
        assert_eq!(fx.forge_state("merged"), None, "{outcome}");
        assert!(host.landings().is_empty(), "{outcome}");
        assert!(host.completion_notes().is_empty(), "{outcome}");
        assert_eq!(host.status(TASK_ID), TaskStatus::Review, "{outcome}");
        assert!(orbit_types::workflow::pr_completion_has_merge_provenance(
            &host.history(TASK_ID)
        ));
        test_env::record_scenario_pass(&format!("merge-refusal-{outcome}"));
    }
    ambiguous_reconciliation_refuses(sandbox, "server_error", "Server Error (HTTP 502)");
    ambiguous_reconciliation_refuses(sandbox, "decode", "unexpected end of JSON input");
    ambiguous_reconciliation_refuses(sandbox, "decode_truncated", "unexpected end of JSON input");
}

/// Each uncertain merge outcome, with its original diagnostic, runs the same
/// evidence matrix: an unmerged, mismatched or unreadable reconciliation read
/// keeps the failure, with one merge request and at most one further read.
fn ambiguous_reconciliation_refuses(sandbox: &Path, outcome: &str, diagnostic: &str) {
    for case in [
        "open",
        "closed",
        "contradictory",
        "missing_merge_commit",
        "missing_merge_time",
        "malformed_merge_time",
        "malformed_merge_commit",
        "missing_head",
        "missing_state",
        "head",
        "branch",
        "base",
        "pr_number",
        "repository",
        "missing_identity",
        "missing_base_pin",
        "missing_head_pin",
        "missing_candidate_pin",
        "read_auth",
        "read_502",
        "read_invalid",
        "zero_budget",
    ] {
        let (fx, host) = fx_host(sandbox);
        open_for_completion(&fx, &host);
        fx.script_merges(&[outcome]);
        let mut evidence = json!({"number":42,"url":"https://github.com/orbit/test/pull/42",
            "state":"MERGED","mergedAt":"2026-11-05T08:24:36Z","mergeCommit":{"oid":fx.candidate},
            "headRefName":BRANCH,"headRefOid":fx.candidate,"baseRefName":BASE});
        match case {
            "open" => evidence["state"] = json!("OPEN"),
            "closed" => {
                evidence["state"] = json!("CLOSED");
                evidence["mergedAt"] = Value::Null;
                evidence["mergeCommit"] = Value::Null;
            }
            "contradictory" => evidence["state"] = json!("CLOSED"),
            "missing_merge_commit" => evidence["mergeCommit"] = Value::Null,
            "missing_merge_time" => evidence["mergedAt"] = Value::Null,
            "malformed_merge_time" => evidence["mergedAt"] = json!("not a timestamp"),
            "malformed_merge_commit" => evidence["mergeCommit"] = json!({"oid":"not a commit"}),
            "missing_head" => evidence["headRefOid"] = Value::Null,
            "missing_state" => {
                evidence.as_object_mut().unwrap().remove("state");
            }
            "head" => evidence["headRefOid"] = json!(fx.base_sha),
            "branch" => evidence["headRefName"] = json!("other-branch"),
            "base" => evidence["baseRefName"] = json!("other-base"),
            "pr_number" => evidence["number"] = json!(43),
            "repository" => evidence["url"] = json!("https://github.com/other/repo/pull/42"),
            "missing_identity" => {
                evidence.as_object_mut().unwrap().remove("url");
            }
            "read_auth" => fx.write_forge("reconcile-error", "gh: Bad credentials (HTTP 401)"),
            "read_502" => fx.write_forge("reconcile-error", "gh: Server Error (HTTP 502)"),
            "read_invalid" => evidence = json!("not PR metadata"),
            "zero_budget" | "missing_base_pin" | "missing_head_pin" | "missing_candidate_pin" => {}
            _ => unreachable!(),
        }
        // OPEN is explicitly unmerged; the contradictory row retains merge evidence.
        if case == "open" {
            evidence["mergedAt"] = Value::Null;
            evidence["mergeCommit"] = Value::Null;
        }
        fx.write_forge("reconcile-status", evidence.to_string());
        let mut input = fx.complete_input();
        if case == "zero_budget" {
            input["max_wait_seconds"] = json!(0);
        }
        let missing_pin = match case {
            "missing_base_pin" => Some("base"),
            "missing_head_pin" => Some("head"),
            "missing_candidate_pin" => Some("published_head_sha"),
            _ => None,
        };
        if let Some(pin) = missing_pin {
            input.as_object_mut().unwrap().remove(pin);
        }
        let error = action_err(&host, "pr_complete", &input).to_string();
        assert!(
            error.contains(diagnostic),
            "{outcome} {case}: original diagnostic: {error}"
        );
        assert!(
            error.contains("read-only reconciliation was inconclusive"),
            "{case}: {error}"
        );
        assert_eq!(
            fx.merge_requests(),
            squash(&fx.candidate),
            "{case}: no second mutation"
        );
        assert_eq!(
            fx.status_reads(),
            if case == "zero_budget" || missing_pin.is_some() {
                1
            } else {
                2
            },
            "{case}: bounded read"
        );
        assert_eq!(host.status(TASK_ID), TaskStatus::Review, "{case}");
        assert!(host.landings().is_empty(), "{case}");
        assert!(host.completion_notes().is_empty(), "{case}");
        assert_eq!(
            host.history(TASK_ID)
                .iter()
                .filter(
                    |row| row.event == orbit_types::workflow::PR_COMPLETION_MUTATION_STARTED_EVENT
                )
                .count(),
            1,
            "{case}"
        );
        assert_eq!(fx.head(), fx.candidate, "{case}: no rewrite");
        assert!(orbit_types::workflow::pr_completion_has_merge_provenance(
            &host.history(TASK_ID)
        ));
        test_env::record_scenario_pass(&format!(
            "ambiguous-reconciliation-refused-{outcome}-{case}"
        ));
    }
}

/// Shared by the two refresh-refusal tests: after one base-modification refusal, the fresh read in each case must refuse without a second merge request, leaving the checkout, landings and task untouched.
fn assert_refresh_refuses(sandbox: &Path, cases: &[(&str, bool, &str, &str, &str)]) {
    for &(case, reviewed, outcome, checks, refusal) in cases {
        let (fx, host) = fx_host(sandbox);
        open_for_completion(&fx, &host);
        fx.script_checks(&["success", checks]);
        fx.script_merges(&[outcome]);
        let input = if reviewed {
            fx.complete_input()
        } else {
            fx.complete_ungated_input()
        };
        let error = complete_with_logical_clock(&host, &input).unwrap_err();
        assert!(error.to_string().contains(refusal), "{case}: {error}");
        assert_eq!(fx.merge_requests().len(), 1, "{case}: no second mutation");
        // One open read, then one fresh read. A second merged `pr view`
        // increments `merged-reads` and fails this exact total.
        assert_eq!(fx.status_reads(), 2, "{case}: one fresh read");
        assert_eq!(fx.head(), fx.candidate, "{case}: no local rewrite");
        assert!(host.landings().is_empty(), "{case}");
        assert!(host.completion_notes().is_empty(), "{case}");
        assert_eq!(host.status(TASK_ID), TaskStatus::Review, "{case}");
    }
}

fn a_base_race_refresh_refuses_a_changed_candidate_without_another_merge(sandbox: &Path) {
    assert_refresh_refuses(
        sandbox,
        &rows_by_name! {
            "moved head" => (true, "base_modified+head_moved", "success", "headRefOid");
            "moved head, ungated" => (false, "base_modified+head_moved", "success", "headRefOid");
            "repointed base" => (true, "base_modified+retargeted", "success", "baseRefName");
            "repointed base, ungated" => (false, "base_modified+retargeted", "success", "baseRefName");
            "other head merged" => (true, "base_modified+merged_other_head", "success", "headRefOid");
            "closed" => (true, "base_modified", "closed", "closed without being merged");
            "contradictory" => (true, "base_modified", "contradictory", "contradictory merge state")
        },
    );
}

fn a_base_race_refresh_refuses_unmet_gates_without_another_merge(sandbox: &Path) {
    assert_refresh_refuses(
        sandbox,
        &rows_by_name! {
            "failed checks" => (true, "base_modified", "failure", "status check 'test' failed");
            "review required" => (false, "base_modified", "review_required", "REVIEW_REQUIRED");
            "policy disallowed" => (true, "base_modified+policy_disallowed", "success", "no permitted merge method");
            "conflict on a reviewed head" => (true, "base_modified", "dirty", "review_gate_stale")
        },
    );
}

fn an_already_merged_refresh_reconciles_without_another_merge_request(sandbox: &Path) {
    for (outcome, reviewed) in [
        ("server_error+merged", true),
        ("server_error+merged", false),
        ("internal_error+merged", true),
        ("bad_gateway+merged", true),
        ("unavailable+merged", true),
        ("gateway_timeout+merged", true),
        ("empty_error_body+merged", true),
        ("decode+merged", true),
        ("decode_truncated+merged", true),
        ("base_modified+merged", true),
    ] {
        let (fx, host) = fx_host(sandbox);
        open_for_completion(&fx, &host);
        fx.script_merges(&[outcome]);
        let input = if reviewed {
            fx.complete_input()
        } else {
            fx.complete_ungated_input()
        };
        let completed = action_ok(&host, "pr_complete", &input);
        assert_eq!(
            fx.merge_requests(),
            squash(&fx.candidate),
            "{outcome}: no second mutation"
        );
        // One open read plus exactly one merged `pr view`. A second merged
        // read increments `merged-reads` and fails this exact total.
        assert_eq!(fx.status_reads(), 2, "{outcome}: exactly one fresh read");
        assert_eq!(fx.forge_calls().last().unwrap(), "pr view");
        let mutations = host
            .history(TASK_ID)
            .into_iter()
            .filter(|row| row.event == orbit_types::workflow::PR_COMPLETION_MUTATION_STARTED_EVENT)
            .collect::<Vec<_>>();
        assert_eq!(mutations.len(), 1, "{outcome}: durable mutation intent");
        let provenance: Value = serde_json::from_str(mutations[0].note.as_ref().unwrap()).unwrap();
        assert_eq!(provenance["head_sha"], fx.candidate);
        assert_eq!(provenance["pr_number"], PR_NUMBER);
        let landed = fx.remote_tip(BASE);
        let merge = &completed["merge"];
        assert_eq!(merge["merged"], true);
        assert_eq!(merge["landed_commit"], landed.as_str());
        assert_eq!(merge["managed_merge"], false);
        assert_eq!(
            merge["delivery_evidence"]["head_sha"],
            fx.candidate.as_str()
        );
        let landings = host.landings();
        if reviewed {
            assert_eq!(landings.len(), 1);
            assert!(!landings[0].managed_merge);
            assert_eq!(landings[0].landed_commit.as_deref(), Some(landed.as_str()));
            assert_eq!(landings[0].reviewed_head_sha, fx.candidate);
        } else {
            assert!(landings.is_empty(), "no review to attribute");
        }
        assert_eq!(host.completion_notes().len(), 1);
        assert!(host.completion_notes()[0].contains(&landed));
        assert_eq!(host.status(TASK_ID), TaskStatus::Done);
        test_env::record_scenario_pass(&format!("reconciled-{outcome}-reviewed-{reviewed}"));
    }
}

fn repeated_base_races_stop_at_the_attempt_ceiling_within_the_wait_budget(sandbox: &Path) {
    for (case, max_wait_seconds, requests, refusal) in rows_by_name! {
        "attempt ceiling" => (30, 3, "attempt 3 of 3");
        "zero budget" => (0, 1, "timed out after 0s");
        "budget spent by the wait" => (5, 1, "timed out after 5s");
    } {
        let (fx, host) = fx_host(sandbox);
        open_for_completion(&fx, &host);
        fx.script_merges(&["base_modified"; 4]);
        let mut input = fx.complete_input();
        input["max_wait_seconds"] = json!(max_wait_seconds);
        let error = action_err(&host, "pr_complete", &input);
        let message = error.to_string();
        assert!(message.contains(refusal), "{case}: {message}");
        assert!(message.contains(BASE_MODIFIED), "{case}: {message}");
        assert!(
            message.contains(&format!("attempt {requests} of 3")),
            "{case}: {message}"
        );
        assert!(message.contains("stays in review"), "{case}: {message}");
        assert_eq!(fx.merge_requests().len(), requests, "{case}");
        assert_eq!(fx.status_reads(), requests, "{case}: one read per request");
        assert_eq!(fx.forge_state("merged"), None, "{case}");
        assert!(host.completion_notes().is_empty(), "{case}");
        assert_eq!(host.status(TASK_ID), TaskStatus::Review, "{case}");
    }
}

// Reviewed-candidate binding at publication
fn pr_open_accepts_a_fresh_stacked_base_at_the_landing_tip(sandbox: &Path) {
    let (fx, host) = fx_host(sandbox);
    fx.git(&["branch", "main", &fx.base_sha]);
    fx.git(&["push", "origin", "main"]);
    assert_eq!(fx.remote_tip(BASE), fx.remote_tip("main"));
    let mut input = fx.open_input(&fx.candidate, &fx.base_sha);
    input["landing_branch"] = json!("main");
    let opened = action_ok(&host, "pr_open", &input);
    assert_eq!(opened["pr_created"], true);
    assert_eq!(fx.forge_state("pr-base").as_deref(), Some(BASE));
    assert_eq!(fx.forge_state("pr-head").as_deref(), Some(BRANCH));
    input["pr_number"] = json!(PR_NUMBER);
    action_ok(&host, "pr_promote", &input);
    assert_eq!(host.status(TASK_ID), TaskStatus::Review);
    assert!(host.comments(TASK_ID).is_empty());
}

fn pr_promote_records_the_pull_request_page_with_its_number(sandbox: &Path) {
    let (fx, host) = fx_host(sandbox);
    let mut input = fx.open_input(&fx.candidate, &fx.base_sha);
    let opened = action_ok(&host, "pr_open", &input);
    let pr_url = opened["pr_url"].as_str().unwrap();
    assert!(pr_url.starts_with("https://"), "{opened}");
    input["pr_number"] = opened["pr_number"].clone();
    input["pr_url"] = json!(pr_url);
    action_ok(&host, "pr_promote", &input);
    assert_eq!(host.status(TASK_ID), TaskStatus::Review);
    assert_eq!(
        host.task(TASK_ID).external_refs,
        vec![ExternalRef {
            system: GITHUB_PR_EXTERNAL_REF_SYSTEM.to_string(),
            id: PR_NUMBER.to_string(),
            url: Some(pr_url.to_string()),
        }]
    );
    let unlinked = DeliveryHost::new(&fx.repo, TaskStatus::InProgress);
    input["pr_url"] = json!("javascript:alert(1)");
    action_ok(&unlinked, "pr_promote", &input);
    let refs = unlinked.task(TASK_ID).external_refs;
    assert_eq!(refs.len(), 1, "{refs:?}");
    assert_eq!(refs[0].id, PR_NUMBER);
    assert_eq!(refs[0].url, None, "only an https page is recorded");
}

fn pr_open_refuses_a_stacked_base_already_merged_into_the_landing_branch(sandbox: &Path) {
    let mut fx = Fixture::new(sandbox);
    fx.git(&["branch", "main", &fx.base_sha]);
    fx.advance_base_and_rebase();
    fx.base_sha = fx.local_tip(BASE);
    fx.candidate = fx.head();
    fx.git(&["checkout", "main"]);
    fx.git(&["merge", "--no-ff", BASE, "-m", "Merge stacked base"]);
    fx.git(&["push", "origin", "main"]);
    fx.git(&["checkout", BRANCH]);
    assert_ne!(fx.base_sha, fx.remote_tip("main"));
    let host = DeliveryHost::new(&fx.repo, TaskStatus::InProgress);
    let mut input = fx.open_input(&fx.candidate, &fx.base_sha);
    input["landing_branch"] = json!("main");
    input["pr_number"] = json!(PR_NUMBER);
    for phase in ["pr_open", "pr_promote"] {
        let error = action_err(&host, phase, &input);
        assert!(error.to_string().contains("already landed"), "{error}");
        assert_eq!(host.status(TASK_ID), TaskStatus::InProgress);
    }
    assert!(fx.forge_calls().is_empty());
    let comments = host.comments(TASK_ID);
    assert_eq!(comments.len(), 1, "the same handoff phase is recorded once");
    for comment in comments {
        assert_failure_comment(&comment.message);
    }
}

fn pr_open_judges_a_stacked_repair_by_its_own_marker_not_its_fixes_quote(sandbox: &Path) {
    const ORIGINAL: &str = "feat: original [ORB-21284]";
    const REPAIR: &str = "fix: first repair [ORB-21300]";
    let repair_message =
        format!("{REPAIR}\n\nFixes: 5cac195ba9ab (\"{ORIGINAL}\")\nRegression-From: ORB-21284");
    for (case, repair_landed) in [("repair unmerged", false), ("repair landed", true)] {
        let mut fx = Fixture::new(sandbox);
        fx.git(&["branch", "main", &fx.base_sha]);
        fx.git(&["checkout", "main"]);
        fx.write_repo("original.txt", "original\n");
        fx.git(&["add", "original.txt"]);
        fx.git(&["commit", "-m", ORIGINAL]);
        if repair_landed {
            // A squash merge: the repair's subject survives, its sha does not.
            fx.write_repo("repair.txt", "repaired\n");
            fx.git(&["add", "repair.txt"]);
            fx.git(&["commit", "-m", REPAIR]);
        }
        fx.git(&["push", "origin", "main"]);
        fx.git(&["checkout", BASE]);
        fx.write_repo("payload.txt", "repaired\n");
        fx.git(&["add", "payload.txt"]);
        fx.git(&["commit", "-m", &repair_message]);
        fx.git(&["push", "origin", BASE]);
        fx.git(&["checkout", BRANCH]);
        fx.rebase_candidate();
        let host = DeliveryHost::new(&fx.repo, TaskStatus::InProgress);
        let mut input = fx.open_input(&fx.candidate, &fx.base_sha);
        input["landing_branch"] = json!("main");
        if repair_landed {
            let error = action_err(&host, "pr_open", &input);
            assert!(
                error.to_string().contains("already landed"),
                "{case}: {error}"
            );
            assert!(error.to_string().contains("[ORB-21300]"), "{case}: {error}");
            assert!(
                !error.to_string().contains("[ORB-21284]"),
                "{case}: {error}"
            );
            assert!(fx.forge_calls().is_empty(), "{case}");
        } else {
            let opened = action_ok(&host, "pr_open", &input);
            assert_eq!(opened["pr_created"], true, "{case}: {opened}");
            assert_eq!(fx.forge_state("pr-base").as_deref(), Some(BASE), "{case}");
        }
    }
}

fn pr_open_refuses_a_head_or_base_other_than_the_reviewed_candidate(sandbox: &Path) {
    for case in ["unreviewed commit on the head", "rebased onto another base"] {
        let (fx, host) = fx_host(sandbox);
        let (reviewed_head, reviewed_base) = match case {
            "unreviewed commit on the head" => {
                fx.commit("src/unreviewed.txt", "later edit\n");
                (fx.candidate.clone(), fx.base_sha.clone())
            }
            _ => {
                let reviewed_base = fx.base_sha.clone();
                fx.advance_base_and_rebase();
                (fx.head(), reviewed_base)
            }
        };
        let base_sha = fx.local_tip(BASE);
        let mut input = fx.open_input(&reviewed_head, &reviewed_base);
        input["base_sha"] = json!(base_sha);
        let error = action_err(&host, "pr_open", &input);
        assert!(
            error.to_string().contains("review_gate_stale"),
            "{case}: {error}"
        );
        assert!(fx.forge_calls().is_empty(), "{case}: forge never asked");
        assert_eq!(fx.forge_state("pr-head"), None, "{case}: no PR exists");
        let comments = host.comments(TASK_ID);
        assert_eq!(comments.len(), 1, "{case}: one failed-handoff record");
        assert_failure_comment(&comments[0].message);
        assert_eq!(host.status(TASK_ID), TaskStatus::InProgress, "{case}");
        let mut current = fx.open_input(&fx.head(), &base_sha);
        current["base_sha"] = json!(base_sha);
        let opened = action(&host, "pr_open", &current)
            .unwrap_or_else(|error| panic!("{case}: current candidate: {error}"));
        assert_eq!(opened["pr_created"], true, "{case}");
        assert_eq!(fx.forge_state("pr-head").as_deref(), Some(BRANCH));
        assert_eq!(fx.forge_state("pr-base").as_deref(), Some(BASE));
    }
}

/// [ORB-13989] The settled review's "Review fixes" section is published with the PR it explains: appended to a body the run supplied, and to the body Orbit generates when none was supplied.
fn pr_open_appends_the_review_fixes_section_to_the_published_body(sandbox: &Path) {
    let section = "## Review fixes\n\n- `F1` [high] Missing guard — added the guard";
    for supplied in [Some("Operator-written body."), None] {
        let (fx, host) = fx_host(sandbox);
        let mut input = fx.open_input(&fx.candidate, &fx.base_sha);
        input["review_fixes"] = json!(section);
        if let Some(body) = supplied {
            input["body"] = json!(body);
        }
        let opened = action_ok(&host, "pr_open", &input);
        assert_eq!(opened["pr_created"], true);
        let body = fx.forge_state("pr-body").unwrap();
        assert!(body.trim_end().ends_with(section));
        if let Some(supplied) = supplied {
            assert!(body.starts_with(supplied), "{body}");
        } else {
            assert!(body.len() > section.len() + 2);
        }
    }
}

// Required validation before publication
fn required_validation_refuses_a_failing_candidate_until_a_committed_repair_passes(sandbox: &Path) {
    let (fx, host) = fx_host(sandbox);
    // Comparable base-pass control: both executions declare the same selection and a counted check; candidate validation still fails.
    let format_check = r#"printf '%s' '{"schema_version":1,"selection":{"packages":["fixture"]},"tests_run":1}' > "$ORBIT_VALIDATION_SUMMARY";
         test ! -e src/feature.txt || grep -qx formatted src/feature.txt ||
         { echo 'src/feature.txt: not formatted' >&2; exit 3; }"#;
    host.require_commands(&["echo suite-ok", format_check]);
    let remote_before = fx.remote_tip(BRANCH);
    let message = validate_err(&fx, &host);
    assert!(
        message.contains("required validation")
            && message.contains(&fx.candidate)
            && message.contains("exit 3")
            && message.contains(&format!("validation/{RUN_ID}/1.json")),
        "the refusal names the candidate, exit code and log: {message}"
    );
    assert!(
        !baseline_red(&message)
            && message.contains("failure was not reproduced")
            && !message.contains("candidate introduced"),
        "a failure the base does not share stays the candidate's: {message}"
    );
    let passed = host.run_log("0.json");
    assert_eq!(passed["command"], "echo suite-ok");
    assert_eq!(passed["exit_code"], 0);
    assert_eq!(passed["output"], "suite-ok");
    let failed = host.run_log("1.json");
    assert_eq!(failed["exit_code"], 3);
    assert_eq!(failed["tested_head"], fx.candidate.as_str());
    assert_eq!(failed["base_sha"], fx.base_sha.as_str());
    assert_eq!(failed["baseline"]["decision"], "passed");
    let base_log = host.run_log("1.baseline.json");
    assert_eq!(base_log["exit_code"], 0, "the base ran the same command");
    assert_eq!(
        base_log["summary"]["selection"],
        failed["summary"]["selection"]
    );
    assert_eq!(base_log["summary"]["tests_run"], 1);
    assert_eq!(failed["failure_kind"], "candidate");
    assert_eq!(
        failed["output"],
        format!(
            "src/feature.txt: not formatted\nRequired validation PATH={}",
            std::env::var("PATH").unwrap()
        )
    );
    assert_eq!(fx.remote_tip(BRANCH), remote_before, "nothing was pushed");
    fx.write_repo("src/feature.txt", "formatted\n");
    let dirty = action_err(&host, "candidate_validate", &fx.validate_input());
    assert!(
        dirty
            .to_string()
            .contains("staged, tracked, or untracked changes")
    );
    fx.git(&["commit", "-am", "format feature"]);
    let repaired = fx.head();
    let validated = validate_ok(&fx, &host);
    assert_eq!(validated["decision"], "passed");
    assert_eq!(validated["tested_head"], repaired.as_str());
    assert_eq!(
        validated["commands"],
        json!(["echo suite-ok", format_check])
    );
    assert_eq!(validated["validation"].as_array().unwrap().len(), 2);
    let log = host.run_log("1.json");
    assert_eq!(log["exit_code"], 0, "the retry replaces the failing log");
    assert_eq!(log["tested_head"], repaired.as_str());
    let attempt = &log["timing"]["attempts"][0];
    assert!(attempt["process_ms"].is_u64());
    assert_eq!(attempt["admission_waits"]["deadline_extension_ms"], 0);
    assert_eq!(
        attempt["phase_timings"],
        json!({"compile_ms": null, "test_ms": null, "package_timings": null}),
        "a counted check without phase measurements must not fabricate timings"
    );
    assert!(host.run_log("0.json")["timing"]["attempts"][0]["phase_timings"].is_null());
    let measured = r#"printf '%s' '{"schema_version":1,"selection":{"packages":["fixture"]},"tests_run":1,"compile_ms":11,"test_ms":22,"package_timings":[{"package":"fixture","compile_ms":11,"test_ms":22}]}' > "$ORBIT_VALIDATION_SUMMARY""#;
    host.require_commands(&[measured]);
    validate_ok(&fx, &host);
    let measured_log = host.run_log("0.json");
    assert_eq!(
        measured_log["timing"]["attempts"][0]["phase_timings"]["compile_ms"],
        11
    );
    assert_eq!(
        measured_log["timing"]["attempts"][0]["phase_timings"]["test_ms"],
        22
    );
    let original_bytes = serde_json::to_vec(&failed).unwrap();
    let archive = format!(
        "validation/{RUN_ID}/attempts/{}.json",
        sha256_hex(&original_bytes)
    );
    assert_eq!(host.validation_log(TASK_ID, &archive), failed);
}

fn required_validation_cleans_its_python_cache_with_readonly_trash(sandbox: &Path) {
    let (fx, host) = fx_host(sandbox);
    let home = sandbox.join("home");
    for dir in [home.join(".local/share/Trash"), home.join(".Trash")] {
        fs::create_dir_all(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o555)).unwrap();
    }
    fx.write_repo("orbit_validation_fixture.py", "answer = 42\n");
    fx.git(&["add", "orbit_validation_fixture.py"]);
    fx.git(&["commit", "-m", "add validation import"]);
    host.require_commands(&[r#"unset PYTHONDONTWRITEBYTECODE
python3 -c 'from pathlib import Path
import orbit_validation_fixture as fixture
cache = Path(fixture.__spec__.cached)
assert fixture.answer == 42 and cache.is_file(), cache
print(cache)'"#]);

    let validated = validate_ok(&fx, &host);

    assert_eq!(validated["decision"], "passed");
    let log = host.run_log("0.json");
    let cache = Path::new(log["output"].as_str().unwrap());
    assert!(cache.is_absolute());
    assert!(
        !cache.starts_with(&fx.repo),
        "run cache was in the checkout: {cache:?}"
    );
    assert!(!cache.exists(), "run cache survived validation: {cache:?}");
    assert!(!fx.repo.join("__pycache__").exists());

    fx.write_repo("fixture.pyc", "intentional fixture");
    let dirty = validate_err(&fx, &host);
    assert!(
        dirty.contains("staged, tracked, or untracked changes"),
        "expected the normal dirty checkout refusal: {dirty}"
    );
    assert_eq!(
        fs::read(fx.repo.join("fixture.pyc")).unwrap(),
        b"intentional fixture"
    );
}

fn required_validation_retains_reported_evidence_after_scratch_lifetime(sandbox: &Path) {
    let fx = Fixture::new(sandbox);
    let script = sandbox.join("report-evidence.py");
    let source = sandbox.join("raw-failure.log");
    let observed = sandbox.join("evidence-directory");
    let raw = format!(
        "{}        FAIL [0.001s] fixture::suite broken\n  scenario: middle-failure\n  assertion: durable-detail\n{}",
        "héád noise\n".repeat(20000),
        "tail noise\n".repeat(20000)
    );
    fs::write(&source, &raw).unwrap();
    fs::write(&script, r#"import hashlib, json, os, sys
from pathlib import Path
mode, source, observed = sys.argv[1:]
if not Path('src/feature.txt').exists() and mode not in ('both', 'partial-both'):
    sys.exit(0)
if 'ORBIT_COMMAND_EVIDENCE_DIR' not in os.environ:
    Path(observed).write_text('unavailable-evidence-directory')
    sys.stdout.write(Path(source).read_text())
    sys.exit(3)
directory = Path(os.environ['ORBIT_COMMAND_EVIDENCE_DIR'])
Path(observed).write_text(str(directory))
raw = Path(source).read_bytes()
if mode == 'oversized': raw = b'x' * (1048576 + 1)
if mode == 'invalid-utf8': raw = b'\xff\xfe'
if mode == 'redacted': raw = b'Authorization: Bearer fixture-secret-token\n'
name = 'runner.log'
path = directory / name
path.write_bytes(raw)
if mode == 'symlink':
    path.unlink()
    path.symlink_to(source)
if mode == 'fifo':
    path.unlink()
    os.mkfifo(path)
entry = dict(name=name, source='logs/runner.log', bytes=len(raw), sha256=hashlib.sha256(raw).hexdigest(), complete=not mode.startswith('partial'))
manifest = dict(schema_version=1, invocation=os.environ['ORBIT_COMMAND_EVIDENCE_INVOCATION'], files=[entry])
if mode == 'foreign': manifest['invocation'] = 'another-command'
if mode == 'outside': entry['name'] = source
if mode == 'outside-source': entry['source'] = '../runner.log'
if mode == 'digest': entry['sha256'] = '0' * 64
if mode == 'size': entry['bytes'] += 1
if mode == 'malformed': manifest['unexpected'] = True
if mode == 'malformed-secret': manifest['ghp_' + 'Q' * 34] = True
if mode == 'missing-complete': del entry['complete']
if mode == 'total-oversized':
    raw = b'x' * 600000
    path.write_bytes(raw)
    entry.update(bytes=len(raw), sha256=hashlib.sha256(raw).hexdigest())
    (directory / 'another.log').write_bytes(raw)
    manifest['files'].append(dict(entry, name='another.log'))
(directory / 'manifest.json').write_text(json.dumps(manifest))
if mode == 'manifest-oversized':
    (directory / 'manifest.json').write_text(' ' * (16384 + 1))
if mode == 'parent-swap':
    directory.rename(directory.with_name('anchored-renamed'))
    directory.symlink_to(Path(source).parent, target_is_directory=True)
if mode == 'manifest-symlink':
    (directory / 'manifest.json').unlink()
    (directory / 'manifest.json').symlink_to(source)
if mode == 'both' or mode.startswith(('partial-', 'secret-')):
    print('test broken ... FAILED')
else:
    sys.stdout.write(Path(source).read_text())
sys.exit(3)
"#).unwrap();
    let mut measurements = Vec::new();
    for route in ["candidate_validate", "claim_validate"] {
        for mode in concat!(
            "complete both partial-ghp partial redacted partial-token partial-key partial-assignment partial-bearer partial-utf8 partial-both secret-complete malformed malformed-secret missing-complete ",
            "foreign outside outside-source symlink fifo manifest-symlink manifest-oversized total-oversized invalid-utf8 parent-swap oversized digest size unknown-write foreign-owner",
        )
        .split_whitespace()
        {
            // Synthetic bytes only: incomplete source payloads are withheld regardless of credential shape or where UTF-8 was cut.
            let reported: Vec<u8> = match mode {
                "partial-ghp" | "partial-both" => {
                    format!("{}ghp_{}", " ".repeat(1048576 - 38), "Q".repeat(34))
                        .into_bytes()
                }
                "partial-token" => b"github_pat_QQQQQQQ".to_vec(),
                "partial-key" => {
                    b"sk-QQQQQQQ\nglpat-QQQQQQQ\nAIzaQQQQQQQ\nAKIAQQQQQQQ\nnpm_QQQQQQQ\nxoxb-QQQQ".to_vec()
                }
                "partial-assignment" => {
                    b"aws_secret_access_key=QQQQ\n{\"api_key\":\"QQQQ\nQQQQ".to_vec()
                }
                "partial-bearer" => {
                    b"Authorization: Bearer QQQQ\nBearer [REDACTED_AUTH]".to_vec()
                }
                "partial-utf8" => b"{\"api_key\":\"QQQQ\nQQQQ\xf0\x9f".to_vec(),
                "secret-complete" => {
                    format!(
                        "{}ghp_{}\nsk-{}\nglpat-{}\ngithub_pat_{}\nAIza{}\nAKIA{}\nnpm_{}\nxoxb-{}\naws_secret_access_key=QQQQ\n{{\"api_key\":\"QQQQ\"}}\nBearer QQQQ\nBearer [REDACTED_AUTH]\n",
                        " ".repeat(16384 - 38), "Q".repeat(36),
                        "Q".repeat(20), "Q".repeat(20), "Q".repeat(22),
                        "Q".repeat(35), "Q".repeat(16), "Q".repeat(36), "Q".repeat(10),
                    ).into_bytes()
                }
                "redacted" => b"Authorization: Bearer fixture-secret-token\n".to_vec(),
                _ => raw.as_bytes().to_vec(),
            };
            let boundary_case = mode.starts_with("partial-")
                || matches!(mode, "secret-complete" | "malformed-secret");
            let boundary_source = sandbox.join("boundary-source.log");
            fs::write(&boundary_source, &reported).unwrap();
            let command_source = if boundary_case {
                &boundary_source
            } else {
                &source
            };
            let host = DeliveryHost::new(&fx.repo, TaskStatus::InProgress);
            *locked(&host.fail_evidence_writes) = mode == "unknown-write";
            if mode == "foreign-owner" {
                locked(&host.tasks).get_mut(TASK_ID).unwrap().job_run_id =
                    Some("foreign-run".into());
            }
            let command = format!(
                "python3 '{}' {mode} '{}' '{}'",
                script.display(),
                command_source.display(),
                observed.display()
            );
            host.require_commands(&[&command]);
            let input = if route == "candidate_validate" { fx.validate_input() } else { fx.claim_input() };
            let outcome = action(&host, route, &input);
            if mode == "foreign-owner" && route == "candidate_validate" {
                assert!(outcome.unwrap_err().to_string().contains("does not own"));
                assert!(locked(&host.artifacts).is_empty());
                continue;
            }
            if matches!(mode, "both" | "partial-both") {
                assert_eq!(outcome.unwrap()["decision"], "passed_with_known_red");
            } else {
                let failure = outcome.unwrap_err().to_string();
                assert!(failure.contains("exit 3"), "{route}/{mode}: {failure}");
            }
            if mode == "partial-both" {
                let replay = action_ok(&host, route, &input);
                assert_eq!(replay["decision"], "passed_with_known_red");
            }
            let ephemeral = fs::read_to_string(&observed).unwrap();
            assert!(!Path::new(&ephemeral).exists());
            let read = |path: &str| -> Value {
                if route == "candidate_validate" {
                    host.validation_log(TASK_ID, path)
                } else {
                    host.claim_log(path)
                }
            };
            let log_path = if route == "candidate_validate" {
                format!("validation/{RUN_ID}/0.json")
            } else {
                "validation/claim-landing/0.failed.json".into()
            };
            let log = read(&log_path);
            assert_eq!(log["exit_code"], 3);
            if mode == "partial-both" {
                assert_eq!(log["baseline"]["cached"], true);
            }
            let evidence = &log["timing"]["attempts"][0]["command_evidence"];
            assert!(log["timing"]["attempts"][0]["evidence_capture_ms"].is_u64());
            measurements.push(json!({"route": route, "mode": mode,
                "raw_bytes": reported.len(), "bounded_bytes": log["output"].as_str().unwrap().len(),
                "capture_ms": log["timing"]["attempts"][0]["evidence_capture_ms"],
                "retention_ms": log["timing"]["evidence_retention_ms"],
                "status": evidence["status"]}));
            match mode {
                "complete" | "both" | "partial" | "redacted" | "foreign-owner" | "parent-swap"
                | "partial-ghp" | "partial-token" | "partial-key" | "partial-assignment"
                | "partial-bearer" | "partial-utf8" | "partial-both" | "secret-complete" => {
                    assert_eq!(evidence["status"], "captured", "{route}/{mode}: {evidence}");
                    let file = &evidence["files"][0];
                    let reference = &file["manifests"][0];
                    let manifest = read(reference["path"].as_str().unwrap());
                    assert_eq!(manifest["task_id"], TASK_ID);
                    assert_eq!(manifest["source_workspace"], fx.repo.to_string_lossy().as_ref());
                    assert_eq!(manifest["provenance"]["command"], command);
                    assert_eq!(
                        manifest["provenance"]["command_sha256"],
                        sha256_hex(command.as_bytes())
                    );
                    assert_eq!(manifest["provenance"]["run_id"], RUN_ID);
                    assert_eq!(manifest["provenance"]["tested_head"], fx.candidate);
                    assert_eq!(manifest["provenance"]["role"], "candidate");
                    assert_eq!(manifest["file"]["source"], "logs/runner.log");
                    let mut retained = String::new();
                    for chunk in manifest["file"]["chunks"].as_array().unwrap() {
                        let stored = read(chunk["path"].as_str().unwrap());
                        let data = stored["content"].as_str().unwrap();
                        assert_eq!(chunk["offset"], retained.len());
                        assert_eq!(chunk["sha256"], sha256_hex(data.as_bytes()));
                        assert_eq!(
                            chunk["artifact_sha256"],
                            sha256_hex(
                                &serde_json::to_vec(&stored).unwrap()
                            )
                        );
                        retained.push_str(data);
                    }
                    assert_eq!(file["retained_sha256"], sha256_hex(retained.as_bytes()));
                    assert_eq!(file["retained_bytes"], retained.len());
                    assert_eq!(file["source_bytes"], reported.len());
                    assert_eq!(file["source_sha256"], sha256_hex(&reported));
                    let partial = mode.starts_with("partial");
                    assert_eq!(file["complete"], !partial);
                    assert_eq!(evidence["complete"], !partial);
                    assert_eq!(
                        file["raw_complete"],
                        !partial && !matches!(mode, "redacted" | "secret-complete")
                    );
                    if partial {
                        assert!(retained.is_empty(), "{route}/{mode}");
                        assert_eq!(file["partial_source_withheld"], true);
                        assert_eq!(file["redacted"], true);
                    } else if matches!(mode, "redacted" | "secret-complete") {
                        assert!(!retained.contains("fixture-secret-token"));
                        assert_eq!(file["redacted"], true);
                    } else {
                        assert_eq!(retained, raw);
                    }
                    if matches!(mode, "both" | "partial-both") {
                        let base_path = if route == "candidate_validate" {
                            format!("validation/{RUN_ID}/0.baseline.json")
                        } else {
                            "validation/claim-landing/0.baseline.json".into()
                        };
                        let base = read(&base_path);
                        let base_ref = &base["timing"]["attempts"][0]["command_evidence"]["files"]
                            [0]["manifests"][0];
                        let base_manifest = read(base_ref["path"].as_str().unwrap());
                        assert_eq!(base_manifest["provenance"]["tested_head"], fx.base_sha);
                        assert_eq!(base_manifest["provenance"]["role"], "baseline");
                        if partial {
                            assert_eq!(base_manifest["file"]["retained_bytes"], 0);
                            let cache_dir = fx.repo.join(".git/orbit-baseline");
                            for entry in fs::read_dir(cache_dir).unwrap().flatten() {
                                if entry.path().extension().is_some_and(|ext| ext == "json") {
                                    let cached = fs::read_to_string(entry.path()).unwrap();
                                    assert!(!cached.contains("ghp_Q"));
                                }
                            }
                        }
                    } else if !boundary_case {
                        assert!(log["output"].as_str().unwrap().contains("durable-detail"));
                    }
                }
                "unknown-write" => {
                    assert_eq!(evidence["status"], "attachment_unknown");
                    assert_eq!(evidence["complete"], false);
                    assert_eq!(evidence["captured_files"][0]["source"], "logs/runner.log");
                    assert_eq!(evidence["captured_files"][0]["complete"], false);
                    let paths: Vec<_> = if route == "candidate_validate" {
                        locked(&host.artifacts)
                            .keys()
                            .map(|(_, path)| path.clone())
                            .collect()
                    } else {
                        locked(&host.claim_logs).clone()
                    };
                    assert_eq!(
                        paths
                            .iter()
                            .filter(|path| path.contains("/evidence/"))
                            .count(),
                        1,
                        "unknown write is never retried"
                    );
                    assert!(!paths.iter().any(|path| path.ends_with(".manifest.json")));
                }
                _ => {
                    assert_eq!(evidence["status"], "refused", "{route}/{mode}: {evidence}");
                    assert_eq!(evidence["complete"], false);
                    assert!(evidence.get("files").is_none());
                }
            }
            if boundary_case {
                let contents: Vec<Vec<u8>> = if route == "candidate_validate" {
                    locked(&host.artifacts).values().cloned().collect()
                } else {
                    locked(&host.claim_log_contents).values().cloned().collect()
                };
                for bytes in contents {
                    let persisted = String::from_utf8(bytes).unwrap();
                    for fragment in "ghp_Q github_pat_Q sk-QQ glpat-QQ AIzaQQ AKIAQQ npm_QQ xoxb-QQ fixture-secret-token QQQQ".split_whitespace() {
                        assert!(!persisted.contains(fragment), "{route}/{mode}");
                    }
                }
            }
        }
    }
    if let Some(path) = std::env::var_os("EVIDENCE_SCENARIO_REPORT") {
        fs::write(path, serde_json::to_vec_pretty(&measurements).unwrap()).unwrap();
    }
}

/// A failed static guard names no test, so the step error shows the tail of
/// the captured output, not the `PATH` line Orbit appends. A run naming a test
/// keeps `failing: ...`, and both routes keep the log paths and base verdict.
fn a_failing_guard_without_a_test_identity_names_the_output_tail_in_the_step_error(sandbox: &Path) {
    let (fx, host) = fx_host(sandbox);
    let guard = "check-source-style-diff.py: crates/x/src/lib.rs STD-12 R13 line is too wide";
    let command = format!(
        "test ! -e src/feature.txt || {{ echo 'checking' >&2; echo '{guard}' >&2; exit 2; }}"
    );
    host.require_commands(&[&command]);
    for (route, input) in validation_routes(&fx) {
        let message = action_err(&host, route, &input).to_string();
        let tail = format!("no failing test named; the output ends `checking` / `{guard}`");
        for field in [tail.as_str(), "exit 2", "Base verdict:"] {
            assert!(
                message.contains(field),
                "{route}: missing {field}: {message}"
            );
        }
        assert!(
            message.contains("validation/"),
            "{route}: the log paths stay: {message}"
        );
        assert!(
            !message.contains("Required validation PATH="),
            "{route}: the host PATH line is not a failure: {message}"
        );
    }
    // A guard runner prints its finding, then phase timings and make's error.
    let command = format!(
        "test ! -e src/feature.txt || {{ echo '{guard}' >&2; \
         echo 'ci-guardrails-phase: style wall_seconds=1 exit=2' >&2; \
         echo 'make: *** [Makefile:9: ci-guards] Error 2' >&2; exit 2; }}"
    );
    host.require_commands(&[&command]);
    for (route, input) in validation_routes(&fx) {
        let message = action_err(&host, route, &input).to_string();
        assert!(
            message.contains(&format!("no failing test named; the output ends `{guard}`")),
            "{route}: the finding ends the tail: {message}"
        );
        // The error also quotes the command text, so look only at the tail.
        let ends = message.split("the output ends").nth(1).unwrap_or_default();
        let ends = ends.split(". Candidate log").next().unwrap_or_default();
        assert!(
            !ends.contains("ci-guardrails-phase:") && !ends.contains("make: ***"),
            "{route}: phase records and make's error are not in the tail: {message}"
        );
        assert!(message.contains("Base verdict:"), "{route}: {message}");
    }
    // Make's parallel-run notice after the recipe footer is bookkeeping too.
    let command = format!(
        "test ! -e src/feature.txt || {{ echo '{guard}' >&2; \
         echo 'make: *** [Makefile:9: ci-guards] Error 7' >&2; \
         echo 'make: *** Waiting for unfinished jobs....' >&2; exit 7; }}"
    );
    host.require_commands(&[&command]);
    for (route, input) in validation_routes(&fx) {
        let message = action_err(&host, route, &input).to_string();
        assert!(
            message.contains(&format!("no failing test named; the output ends `{guard}`")),
            "{route}: the finding ends the tail: {message}"
        );
        let ends = message.split("the output ends").nth(1).unwrap_or_default();
        let ends = ends.split(". Candidate log").next().unwrap_or_default();
        assert!(
            !ends.contains("Waiting for unfinished jobs"),
            "{route}: make's wait notice is not in the tail: {message}"
        );
    }
    // A primary make error beside progress output stays in the tail.
    let make_error = "make: *** No rule to make target 'missing-input'.  Stop.";
    let command = format!(
        "test ! -e src/feature.txt || {{ echo 'checking prerequisites' >&2; \
         echo \"{make_error}\" >&2; exit 2; }}"
    );
    host.require_commands(&[&command]);
    for (route, input) in validation_routes(&fx) {
        let message = action_err(&host, route, &input).to_string();
        assert!(
            message.contains(&format!(
                "the output ends `checking prerequisites` / `{make_error}`"
            )),
            "{route}: the make error stays in the tail: {message}"
        );
    }
    // A silent failed recipe keeps its footer beside earlier progress output.
    let footer = "make: *** [Makefile:2: all] Error 7";
    let command = format!(
        "test ! -e src/feature.txt || {{ echo 'checking prerequisites' >&2; \
         echo \"{footer}\" >&2; exit 7; }}"
    );
    host.require_commands(&[&command]);
    for (route, input) in validation_routes(&fx) {
        let message = action_err(&host, route, &input).to_string();
        assert!(
            message.contains(&format!(
                "the output ends `checking prerequisites` / `{footer}`"
            )),
            "{route}: the recipe footer stays in the tail: {message}"
        );
    }
    // Five progress lines must not displace the only recipe diagnostic.
    let command = format!(
        "test ! -e src/feature.txt || {{ \
         printf '%s\\n' 'checking toolchain' 'checking manifests' 'checking inputs' \
         'checking prerequisites' 'checking build directory' >&2; \
         echo \"{footer}\" >&2; exit 2; }}"
    );
    host.require_commands(&[&command]);
    for (route, input) in validation_routes(&fx) {
        let message = action_err(&host, route, &input).to_string();
        assert!(
            message.contains(&format!(
                "the output ends `checking manifests` / `checking inputs` / \
                 `checking prerequisites` / `checking build directory` / `{footer}`"
            )),
            "{route}: the five-line tail keeps the recipe error: {message}"
        );
    }
    // Output made only of phase records keeps a non-empty tail.
    let command = "test ! -e src/feature.txt || { \
                   echo 'ci-guardrails-phase: style wall_seconds=1 exit=2' >&2; exit 2; }";
    host.require_commands(&[command]);
    for (route, input) in validation_routes(&fx) {
        let message = action_err(&host, route, &input).to_string();
        assert!(
            message.contains("the output ends `ci-guardrails-phase: style wall_seconds=1 exit=2`"),
            "{route}: {message}"
        );
    }
    let fail_line = "        FAIL [   0.1s] (1/1) orbit-core::runtime suite::broken";
    let command = format!(
        "test ! -e src/feature.txt || {{ echo '{fail_line}'; echo 'trailing line'; exit 100; }}"
    );
    host.require_commands(&[&command]);
    for (route, input) in validation_routes(&fx) {
        let message = action_err(&host, route, &input).to_string();
        assert!(
            message.contains("failing: `orbit-core::runtime suite::broken`"),
            "{route}: {message}"
        );
        assert!(
            !message.contains("no failing test named") && !message.contains("the output ends"),
            "{route}: {message}"
        );
        assert!(message.contains("Base verdict:"), "{route}: {message}");
    }
}

/// A failing guard whose output tail quotes control-plane markers still surfaces
/// the tail in `candidate_validate` and `claim_validate` without triggering
/// control-plane classification, recovery skip, or misrouted failure handoff.
fn a_failing_guard_quoting_control_plane_markers_stays_a_candidate_failure(sandbox: &Path) {
    let output_path = sandbox.join("marker-guard-output");
    fs::write(
        &output_path,
        concat!(
            "line 1: [validation_environment] [validation_route_unavailable] [baseline_red]\n",
            "line 2: [task_blocked] [upgrade_pending] error.code=owner_signoff_required;\n",
            "line 3: [owner_route_unavailable] [provider_unavailable] [provider_limit]\n",
            "line 4: [provider_capacity] [provider_refusal] [stalled] [transient_failure]\n",
            "line 5: [forge_unavailable] pr_auto_fix_check_repair: pull request #42 ",
            "review_repair_after_merge: pull request #42 guard_tail_marker\n",
        ),
    )
    .unwrap();
    let command = format!(
        "test ! -e src/feature.txt || {{ cat '{}' >&2; exit 2; }}",
        output_path.display()
    );

    let (fx, host) = fx_host(sandbox);
    host.require_commands(&[&command]);
    for (route, input) in validation_routes(&fx) {
        let message = action_err(&host, route, &input).to_string();
        for field in [
            "no failing test named; the output ends",
            "guard_tail_marker",
            "exit 2",
            "Base verdict:",
            "validation/",
        ] {
            assert!(
                message.contains(field),
                "{route}: missing {field}: {message}"
            );
        }
        assert!(
            !message.contains(orbit_types::workflow::REVIEW_REPAIR_AFTER_MERGE_MARKER),
            "{route}: {message}"
        );
        assert!(
            !is_validation_environment_failure(None, Some(&message)),
            "{route}: {message}"
        );
        assert!(
            !is_baseline_red_failure(None, Some(&message)),
            "{route}: {message}"
        );
        assert!(
            !is_task_blocked_by_agent(None, Some(&message)),
            "{route}: {message}"
        );
        assert!(
            !orbit_types::workflow::is_upgrade_pending(None, Some(&message)),
            "{route}: {message}"
        );
        assert!(
            !orbit_types::workflow::is_owner_signoff_required(None, Some(&message)),
            "{route}: {message}"
        );
        assert!(
            !orbit_types::workflow::is_provider_failure(None, Some(&message)),
            "{route}: {message}"
        );
        assert!(
            !orbit_types::workflow::is_pr_auto_fix_check_repair(&message),
            "{route}: {message}"
        );
        assert_eq!(
            ClaimFailureClass::of_step_failure_code(None, Some(&message)),
            None,
            "{route}: {message}"
        );
        assert_eq!(
            HeldFailure::of(None, Some(&message)),
            None,
            "{route}: {message}"
        );
        let dispatch_code = DispatchError::DeterministicActionFailed {
            action: route.to_string(),
            message: message.clone(),
        }
        .failure_code();
        assert_eq!(dispatch_code, "pipeline_step_failed", "{route}: {message}");
    }

    let validate_message = validate_err(&fx, &host);
    let handoff = action_ok(
        &host,
        "pr_failure_handoff",
        &json!({
            "failed_step_id": "validate",
            "error_code": "pipeline_step_failed",
            "error_message": validate_message,
            "run_id": RUN_ID,
            "job_input": {"task_ids": [TASK_ID], "base_branch": BASE, "base_sync": "local"},
            "pipeline": {
                "worktree": {"job_run_id": RUN_ID, "workspace_path": fx.repo},
                "sync_base": {"head": BRANCH, "base": BASE, "base_ref": BASE},
            },
        }),
    );
    assert_eq!(handoff["pr_created"], true, "{handoff}");

    // Step recovery must still be invoked (not skipped by unrepairable_failure).
    let (fx, host) = fx_host(sandbox);
    host.require_commands(&[&command]);
    host.script_all(&rows_by_name! {
        "test_stub_worktree" => (json!({
            "job_run_id": RUN_ID,
            "workspace_path": fx.repo,
            "base_sha": fx.base_sha
        }));
        "test_stub_sync_base" => (json!({
            "base_sha": fx.base_sha, "base_ref": BASE, "rewritten": false,
        }));
        "test_stub_recovery" => (json!({"recovered": false}))
    });
    let mut job = job_asset(json!([
        stub_step("worktree"),
        stub_step("sync_base"),
        {
            "id": "validate",
            "recovery_activity": "test_recovery",
            "spec": {"type": "deterministic", "action": "candidate_validate", "config": {}}
        }
    ]));
    let mut catalog = V2ActivityCatalog::new();
    for (name, action) in [
        ("candidate_validate", "candidate_validate"),
        ("test_recovery", "test_stub_recovery"),
    ] {
        catalog.insert(
            name.to_string(),
            ActivityV2 {
                description: format!("`{name}` fixture"),
                input_schema_json: Value::Null,
                output_schema_json: Value::Null,
                fs_profile: None,
                spec: ActivityV2Spec::Deterministic(DeterministicSpec {
                    action: action.to_string(),
                    config: Value::Null,
                }),
            },
        );
    }
    resolve_job_catalog_refs_for_execution(&mut job, &catalog).unwrap();
    let _ = run_job(&host, &job);
    let recovery_input = host.scripted_input("test_stub_recovery");
    assert!(
        recovery_input.get("error_message").is_some(),
        "step recovery should run for candidate guard tail quoting markers: {recovery_input}"
    );

    // Legitimate Orbit-emitted markers stay intact even when guard output quotes other markers.
    let (fx, host) = fx_host(sandbox);
    let shared_command = format!("cat '{}' >&2; exit 2", output_path.display());
    host.require_commands(&[&shared_command]);
    for (route, input) in validation_routes(&fx) {
        let message = action_err(&host, route, &input).to_string();
        assert!(
            is_baseline_red_failure(None, Some(&message)),
            "{route}: {message}"
        );
        assert!(
            !is_validation_environment_failure(None, Some(&message)),
            "{route}: {message}"
        );
        assert!(
            !orbit_types::workflow::is_provider_failure(None, Some(&message)),
            "{route}: {message}"
        );
        assert_eq!(
            ClaimFailureClass::of_step_failure_code(None, Some(&message)),
            Some(ClaimFailureClass::BaselineRed),
            "{route}: {message}"
        );
    }

    let (fx, host) = fx_host(sandbox);
    let network_command = concat!(
        "test ! -e src/feature.txt || { echo '[validation_environment]' >&2; ",
        "echo 'curl: (6) Could not resolve host: forge.invalid' >&2; exit 6; }",
    );
    host.require_commands(&[network_command]);
    let claim_network = action_err(&host, "claim_validate", &fx.claim_input()).to_string();
    assert_eq!(
        ClaimFailureClass::of_step_failure_code(None, Some(&claim_network)),
        Some(ClaimFailureClass::Transient),
        "{claim_network}"
    );
}

fn required_validation_bounds_diagnostics_and_retains_candidate_and_base_logs(sandbox: &Path) {
    let (fx, host) = fx_host(sandbox);
    let output_path = sandbox.join("validation-output");
    let output = format!(
        "foo_bar: passing test stdout\n{}\ntest actual_failure ... FAILED\n",
        "é evidence\n".repeat(12000)
    );
    fs::write(&output_path, &output).unwrap();
    let command = format!(
        "test ! -e src/feature.txt || {{ cat '{}'; exit 3; }}",
        output_path.display()
    );
    host.require_commands(&[&command]);
    for (route, input) in validation_routes(&fx) {
        let message = action_err(&host, route, &input).to_string();
        let (candidate_path, base_path) = if route == "candidate_validate" {
            (
                format!("validation/{RUN_ID}/0.json"),
                format!("validation/{RUN_ID}/0.baseline.json"),
            )
        } else {
            (
                "validation/claim-landing/0.failed.json".into(),
                "validation/claim-landing/0.baseline.json".into(),
            )
        };
        assert!(
            message.len() <= 16 * 1024,
            "{route}: diagnostic bound: {}",
            message.len()
        );
        for field in [
            "actual_failure",
            "exit 3",
            "failure was not reproduced",
            "Neither run declared a selection",
            "source causation is unconfirmed",
            &candidate_path,
            &base_path,
        ] {
            assert!(
                message.contains(field),
                "{route}: missing {field}: {message}"
            );
        }
        assert!(
            !message.contains("candidate introduced"),
            "[F2026-10-378] {route}: a skipped guard proves no source causation: {message}"
        );
        let (log, base) = failed_validation_logs(&host, route);
        assert!(log["output"].as_str().unwrap().starts_with(&output));
        assert_eq!(log["failure_kind"], "candidate");
        assert_eq!(log["tested_head"], fx.candidate);
        assert_eq!(base["base_sha"], fx.base_sha);
        assert_eq!(base["command"], log["command"]);
        assert_eq!(base["exit_code"], 0);
        assert_eq!(base["output"], "", "the base skipped the failing guard");
        if route == "candidate_validate" {
            assert!(message.contains(&command) && message.contains("Base verdict:"));
            assert!(!message.contains("foo_bar:"));
            assert_eq!(log["baseline"]["log"], base_path);
            assert!(log["summary"].is_null() && base["summary"].is_null());
        } else {
            assert!(message.contains(&fx.candidate) && message.contains(&fx.base_sha));
        }
    }
    // Complete identity-less diagnostics establish reproduction even when capture bounds the logs.
    let output = format!("{}\nbase failure evidence\n", "é evidence\n".repeat(12000));
    fs::write(&output_path, &output).unwrap();
    let command = format!("cat '{}'; exit 3", output_path.display());
    host.require_commands(&[&command]);
    for (action_name, input) in validation_routes(&fx) {
        let message = action(&host, action_name, &input).unwrap_err().to_string();
        assert!(message.len() <= 16 * 1024);
        assert!(baseline_red(&message), "{message}");
        let hold = BaselineRedHold::from_text(&message).unwrap();
        assert!(hold.failures.identities[0].starts_with("diagnostic fingerprint sha256:"));
        assert!(!message.contains(&output));
    }
    host.require_commands(&[
        "if test -e src/feature.txt; then exit 3; else orbit-missing-base-tool; fi",
    ]);
    for (route, input) in validation_routes(&fx) {
        let message = action(&host, route, &input).unwrap_err().to_string();
        assert!(
            message.contains("could not be judged")
                && message.contains("source causation is unconfirmed")
                && !message.contains("candidate introduced"),
            "an inconclusive base cannot establish source causation: {message}"
        );
        assert!(!baseline_red(&message), "{message}");
    }
}

/// Identity-less tool failures match only after generic diagnostic normalization.
fn identityless_diagnostics_hold_only_for_matching_completed_runs(sandbox: &Path) {
    let (fx, host) = fx_host(sandbox);
    let diagnostic = "policy denied widget";
    // Shape from the incident's cargo-deny artifact; no parsed test identities.
    let cargo_deny = "advisories FAILED, bans ok, licenses FAILED, sources ok\\nerror[vulnerability]: zip: archive extraction escapes its destination\\n    ┌─ $PWD/Cargo.lock:182:1\\n    ├ ID: RUSTSEC-2026-0368";
    let mut fingerprint = None;
    for (case, candidate, base, candidate_exit, held) in rows_by_name! {
        "plain" => ("policy denied widget", diagnostic, 2, true);
        "ansi" => ("\\033[31mpolicy denied widget\\033[0m", diagnostic, 2, true);
        "whitespace" => ("  policy   denied\\twidget  ", diagnostic, 2, true);
        "paths" => ("policy denied widget\\n$PWD/src/lib.rs\\n/tmp/candidate-123/log", "policy denied widget\\n$PWD/src/lib.rs\\n/tmp/base-456/log", 2, true);
        "noise" => ("PATH=/candidate/bin\\npolicy denied widget\\nfinished in 1.23s", "finished in 9.87s\\npolicy denied widget\\nPATH=/base/bin", 2, true);
        "cargo-deny" => (cargo_deny, cargo_deny, 2, true);
        "diagnostic" => ("policy denied gadget", diagnostic, 2, false);
        "exit" => (diagnostic, diagnostic, 3, false);
        "empty" => ("", "", 2, false);
        "refusal" => ("policy denied widget\\nSKIP: host test unavailable", "policy denied widget\\nSKIP: host test unavailable", 2, false);
        "base-refusal" => (diagnostic, "policy denied widget\\nSKIP: host test unavailable", 2, false);
        "deferral" => ("DEFERRED: bubblewrap unavailable: denied", "DEFERRED: bubblewrap unavailable: denied", 2, false);
    } {
        let command = format!(
            "# {case}\nif test -e src/feature.txt; then printf \"{candidate}\\n\"; exit {candidate_exit}; else printf \"{base}\\n\"; exit 2; fi"
        );
        host.require_commands(&[&command]);
        for (route, input) in validation_routes(&fx) {
            let message = action(&host, route, &input).unwrap_err().to_string();
            assert_eq!(baseline_red(&message), held, "{route} {case}: {message}");
            if held {
                let hold = BaselineRedHold::from_text(&message).unwrap();
                assert_eq!(hold.failures.identities.len(), 1);
                let identity = &hold.failures.identities[0];
                assert!(identity.starts_with("diagnostic fingerprint sha256:"));
                if matches!(case, "plain" | "ansi" | "whitespace") {
                    assert_eq!(
                        fingerprint.get_or_insert_with(|| identity.clone()),
                        identity
                    );
                }
            }
        }
    }
}

/// A missing validation tool is refused with the full searched PATH, both in the action error and the durable command log [ORB-13963], even when the resolved PATH differs from the launcher or exceeds 1024 bytes.
fn missing_required_validation_tool_reports_its_search_path(sandbox: &Path) {
    let fx = Fixture::new(sandbox);
    let launcher_path = std::env::var("PATH").unwrap();
    // Deterministically exercise long, multibyte paths on short-PATH hosts too, without changing the fixture's own tool lookup.
    let long_path = format!("{MINIMAL_PATH}{}", ":/orbit-missing-é".repeat(100));
    for resolved_path in [None, Some(MINIMAL_PATH), Some(long_path.as_str())] {
        let host = DeliveryHost::new(&fx.repo, TaskStatus::InProgress);
        if let Some(path) = resolved_path {
            host.resolve_validation_env(ValidationEnvironment::launcher(vec![(
                "PATH".to_string(),
                path.to_string(),
            )]));
        }
        host.require_commands(&["orbit_missing_validation_tool_13963"]);
        let error = action_err(&host, "candidate_validate", &fx.validate_input());
        let searched_path = resolved_path.unwrap_or(&launcher_path);
        let diagnostic = format!("Required validation PATH={searched_path}");
        assert!(error.to_string().contains(&diagnostic), "{error}");
        let log = host.run_log("0.json");
        assert_eq!(log["exit_code"], 127);
        assert_eq!(log["validation_env"]["path"], searched_path);
        assert!(log["output"].as_str().unwrap().contains(&diagnostic));
    }
}

/// A drain launched from a minimal PATH still validates with the owner's login-shell toolchain, and the log records that the login shell decided PATH [ORB-13987].
fn validation_from_a_minimal_launcher_path_uses_the_login_shell_toolchain(sandbox: &Path) {
    let (fx, host) = fx_host(sandbox);
    let (launcher, shell, tools) = login_shell_toolchain(sandbox);
    host.resolve_validation_env(ValidationEnvironment::resolve(
        &orbit_common::Env::capture(),
        launcher,
        &ValidationEnvPolicy::default(),
        &LoginShell::new(shell, Duration::from_secs(10)),
    ));
    host.require_commands(&[PROFILE_TOOL]);
    let validated = validate_ok(&fx, &host);
    assert_eq!(validated["decision"], "passed");
    assert_eq!(validated["validation_env"]["source"], "login_shell");
    assert_eq!(
        validated["validation_env"]["probe_mode"],
        "interactive_login"
    );
    assert_eq!(
        validated["validation_env"]["fallback_reason"],
        serde_json::Value::Null
    );
    let log = host.run_log("0.json");
    assert_eq!(log["output"], "lint-ok");
    assert_eq!(log["validation_env"]["source"], "login_shell");
    let path = log["validation_env"]["path"].as_str().unwrap();
    assert!(path.starts_with(&format!("{}:", tools.display())) && path.ends_with(MINIMAL_PATH));
    assert_eq!(log["failure_kind"], Value::Null);
}

fn a_missing_validation_tool_is_an_environment_failure(sandbox: &Path) {
    let (fx, host) = fx_host(sandbox);
    let (launcher, _shell, _tools) = login_shell_toolchain(sandbox);
    host.resolve_validation_env(ValidationEnvironment::launcher(launcher));
    host.require_commands(&[PROFILE_TOOL]);
    let remote_before = fx.remote_tip(BRANCH);
    let message = validate_err(&fx, &host);
    assert!(env_failure(&message));
    assert!(
        message.contains(&format!("`{PROFILE_TOOL}`"))
            && message.contains(&format!("PATH={MINIMAL_PATH}"))
            && message.contains("source: launcher_fallback"),
        "the failure reports the tool, PATH and its source: {message}"
    );
    let log = host.run_log("0.json");
    assert_eq!(log["exit_code"], 127);
    assert_eq!(log["failure_kind"], "environment");
    assert_eq!(log["missing_tool"], PROFILE_TOOL);
    assert_eq!(log["validation_env"]["source"], "launcher_fallback");
    assert_eq!(host.status(TASK_ID), TaskStatus::InProgress);
    // The run's failure handoff keeps the unjudged candidate for `orbit job resume`: no `[BLOCKED]` PR, no push, no repair.
    let handoff = failure_handoff_ok(&fx, &host, "validate", "validation_environment", &message);
    assert_eq!(handoff["decision"], "blocked_validation_environment");
    assert_eq!(handoff["head_sha"], fx.candidate.as_str());
    assert_held_without_pr(&fx, &handoff, &remote_before, "missing tool");
    assert_eq!(fx.durable_candidate(&handoff), fx.candidate);
    assert_eq!(fx.head(), fx.candidate);
    assert_eq!(host.status(TASK_ID), TaskStatus::Blocked);
    let comments = host.comments(TASK_ID);
    assert_failure_comment(&comments.last().unwrap().message);
    assert!(comments.last().unwrap().message.contains("missing"));
}

/// The owner validates outside any agent sandbox, so a required command that exits zero after printing a `DEFERRED:` notice never ran its sandbox-confined path before delivery [ORB-15287].
fn a_required_pass_that_deferred_a_sandbox_path_is_an_environment_failure(sandbox: &Path) {
    let (fx, host) = fx_host(sandbox);
    let notice = orbit_exec::bwrap_deferral_notice(
        "sandboxed_path",
        "bwrap: No permissions to create new namespace",
    );
    let remote_before = fx.remote_tip(BRANCH);
    host.require_commands(&[&format!("echo '{notice}' >&2")]);
    let message = validate_err(&fx, &host);
    assert!(env_failure(&message) && message.contains(&notice) && message.contains(&fx.candidate));
    let log = host.run_log("0.json");
    assert_eq!(log["exit_code"], 0, "the process itself succeeded");
    assert_eq!(log["failure_kind"], "environment");
    assert_eq!(log["deferred_notice"], notice.as_str());
    assert_eq!(fx.remote_tip(BRANCH), remote_before, "nothing was pushed");
    // The claimed path validates before publication the same way.
    host.ship_pr();
    let input = fx.claim_input();
    let claim = action_err(&host, "claim_validate", &input);
    assert!(
        is_validation_environment_failure(None, Some(&claim.to_string()))
            && claim.to_string().contains(&notice),
        "{claim}"
    );
    // A real failure alongside the notice stays the candidate's: the base lacks src/feature.txt, so it passes the same command.
    host.require_commands(&[&format!("echo '{notice}' >&2; test ! -e src/feature.txt")]);
    let failed = action_err(&host, "candidate_validate", &fx.validate_input());
    let failed = failed.to_string();
    assert!(
        !env_failure(&failed)
            && failed.contains("failure was not reproduced")
            && !failed.contains("candidate introduced"),
        "a failing gate with a notice is the candidate's failure: {failed}"
    );
    let log = host.run_log("0.json");
    assert_eq!(log["failure_kind"], "candidate");
    // A notice that does not lead its line is not a deferral.
    host.require_commands(&[&format!("echo 'saw {notice}'")]);
    let validated = validate_ok(&fx, &host);
    assert_eq!(validated["decision"], "passed");

    // Git-version-gated test diagnostics use `GIT_FEATURE_NOTE_PREFIX`, not
    // `DEFERRED:`, so a host with Git 2.43 passes required validation on both
    // owner and claimed paths without triggering `deferral_failure` or blocking
    // host coverage judgement.
    let config_get_note = orbit_common::test_env::git_feature_deferral_notice(
        "git version 2.43.0",
        "proc_spawn_lockdown::direct_git_config_and_remote_reads_remain_available",
        "config get",
        "exit status and output of config get",
    );
    let fsck_note = orbit_common::test_env::git_feature_deferral_notice(
        "git version 2.43.0",
        "app::task::pilot::source::tests::source::legacy_dotfile_keep_is_replaced_with_directory_and_passes_ref_checks",
        "fsck ref-name checks",
        "the legacy dotfile fsck assertion",
    );
    let git_note_command = format!("printf '%s\\n%s\\n' '{config_get_note}' '{fsck_note}' >&2");
    host.require_commands(&[&git_note_command]);
    let validated = validate_ok(&fx, &host);
    assert_eq!(validated["decision"], "passed");
    let log = host.run_log("0.json");
    assert!(log["deferred_notice"].is_null(), "{log}");
    assert!(log["host_output_refusal"].is_null(), "{log}");
    let claimed = action_ok(&host, "claim_validate", &input);
    assert_eq!(claimed["commands"], json!([git_note_command]));
    // A real failure beside a git-feature note does not mark the run as
    // deferred or coverage-refused.
    host.require_commands(&[&format!(
        "echo '{config_get_note}' >&2; test ! -e src/feature.txt"
    )]);
    let _ = action_err(&host, "candidate_validate", &fx.validate_input());
    let log = host.run_log("0.json");
    assert!(log["deferred_notice"].is_null(), "{log}");
    assert!(log["host_output_refusal"].is_null(), "{log}");
}

// Deferred sandbox handoff [ORB-15287]
/// An implementer whose affected-test gate passed with only Bubblewrap deferrals hands the gate off instead of failing [ORB-15287].
fn a_documented_bubblewrap_deferral_is_accepted_and_replayed_before_delivery(sandbox: &Path) {
    let (fx, host, gate) = fx_host_gate(sandbox);
    let record = deferral(&fx, &gate.command());
    let handoff = json!({
        "summary": "done",
        "deferred_sandbox_validation": handoff_for(&fx, &record),
    });
    run_implementation(&fx, &host, Some(handoff)).unwrap();
    let kept = host.validation_log(TASK_ID, DEFERRED_SANDBOX_ARTIFACT);
    assert_eq!(kept["run_id"], RUN_ID);
    assert_eq!(kept["deferred"], record);
    assert_eq!(
        host.scripted_input("test_stub_commit")["implementation"]["deferred_sandbox_validation"],
        record,
        "the derived record replaces the handoff in the step's output"
    );
    assert_eq!(
        host.probes(),
        vec![(
            BUBBLEWRAP_NAMESPACE_PROBE.to_string(),
            None,
            fx.repo.clone()
        )],
        "Orbit ran the notices' probe once, in the implementer's checkout and lane"
    );
    assert_eq!(gate.runs(), 1, "the owner ran the deferred gate itself");
    let replay = host.run_log("1.json");
    assert_eq!(replay["command"], gate.command().as_str());
    assert_eq!(replay["deferred_sandbox_replay"], true);
    assert_eq!(replay["exit_code"], 0);
    assert_eq!(replay["summary"]["tests_run"], 3);
    run_implementation(&fx, &host, None).unwrap();
    assert_eq!(gate.runs(), 2);
    gate.defers();
    let held = run_implementation(&fx, &host, None).unwrap_err();
    assert!(env_failure(&held) && held.contains("deferred a sandbox-confined path"));
    gate.executes_nothing();
    let refused = run_implementation(&fx, &host, None).unwrap_err();
    assert!(refused.contains("replayed nothing"), "{refused}");
    gate.fails();
    let red = run_implementation(&fx, &host, None).unwrap_err();
    assert!(baseline_red(&red), "{red}");
    let hold = BaselineRedHold::from_text(&red).unwrap();
    assert!(hold.failures.identities[0].starts_with("diagnostic fingerprint sha256:"));
    gate.executes();
    let runs = gate.runs();
    run_implementation(&fx, &host, Some(json!({ "summary": "done" }))).unwrap();
    assert_eq!(gate.runs(), runs, "nothing is left to replay");
    assert_eq!(
        host.validation_log(TASK_ID, DEFERRED_SANDBOX_ARTIFACT)["deferred"],
        Value::Null
    );
}

/// Every handoff whose derivation is not the sanctioned case, only notices of sandboxes whose probe the lane refuses (Bubblewrap [ORB-15287], Seatbelt [ORB-15409], or both [ORB-15692]), fails the implement step before commit: nothing is validated, replayed or kept, and the failure names what is wrong [ORB-15516].
fn a_deferral_that_is_not_the_sanctioned_case_fails_the_implement_step(sandbox: &Path) {
    let fx = Fixture::new(sandbox);
    let gate = Gate::new(sandbox);
    let valid = deferral(&fx, &gate.command());
    let with = |field: &str, value: Value| {
        let mut record = valid.clone();
        record[field] = value;
        record
    };
    let seatbelt = seatbelt_deferral(&fx, &gate.command());
    let seatbelt_with = |field: &str, value: Value| {
        let mut record = seatbelt.clone();
        record[field] = value;
        record
    };
    let alongside = |line: &str| json!([bwrap_notice(), line]);
    let probe = |exit_code: i32, output: &str| json!({ "command": BUBBLEWRAP_NAMESPACE_PROBE, "exit_code": exit_code, "output": output });
    let seatbelt_probe = |exit_code: i32, output: &str| json!({ "command": SEATBELT_APPLY_PROBE, "exit_code": exit_code, "output": output });
    let none = Value::Null;
    let (not_sanctioned, no_seatbelt, no_ns) = (
        "is not a Bubblewrap, Seatbelt or ps-denied deferral",
        "no refused Seatbelt apply probe",
        "no failing namespace probe",
    );
    // Rows: name => (gate-summary record, the lane's answer to the record's probe, hand-written fields beside `summary`, reason).
    let cases = rows_by_name! {
        "a SKIP line" => (with("notices", alongside("SKIP: shell_child: sandbox unavailable")), none.clone(), none.clone(), not_sanctioned);
        "a notice of neither sandbox" => (with("notices", json!(["DEFERRED: landlock unavailable: confined_child: unsupported"])), none.clone(), none.clone(), not_sanctioned);
        "a Seatbelt denial that is not the guard's notice" => (seatbelt_with("notices", json!(["SKIP: seatbelt_child: sandbox_apply: Operation not permitted"])), none.clone(), none.clone(), not_sanctioned);
        "a Seatbelt notice beside a Bubblewrap one, in a lane that applies Seatbelt" => (seatbelt_with("notices", alongside(&seatbelt_notice())), seatbelt_probe(0, ""), none.clone(), no_seatbelt);
        "a Bubblewrap notice beside a Seatbelt one, in a lane that creates namespaces" => (with("notices", json!([seatbelt_notice(), bwrap_notice()])), probe(0, ""), none.clone(), no_ns);
        "a non-Seatbelt skip beside a Seatbelt notice" => (seatbelt_with("notices", json!([seatbelt_notice(), "SKIP: the sandbox denied running ps: Operation not permitted (os error 1)"])), none.clone(), none.clone(), not_sanctioned);
        "a ps-denied notice in an owner run" => (with("notices", json!([ps_notice()])), none.clone(), none.clone(), "only a claimed leaf on macOS may defer");
        "a lane that answers the Seatbelt probe with the namespace one" => (seatbelt.clone(), valid["probe"].clone(), none.clone(), "names the probe");
        "a lane that applies Seatbelt" => (seatbelt.clone(), seatbelt_probe(0, ""), none.clone(), no_seatbelt);
        "a Seatbelt probe that failed otherwise" => (seatbelt.clone(), seatbelt_probe(1, "sandbox-exec: sandbox_apply: Operation not permitted"), none.clone(), no_seatbelt);
        "a Seatbelt probe carrying the namespace refusal" => (seatbelt.clone(), seatbelt_probe(71, "bwrap: No permissions to create new namespace"), none.clone(), no_seatbelt);
        "a Seatbelt gate that failed" => (seatbelt_with("exit_code", json!(1)), none.clone(), none.clone(), "exited 1");
        "a Seatbelt handoff that claims a pass" => (seatbelt.clone(), none.clone(), json!({ "passed": true }), "unknown field `passed`");
        "no notice" => (with("notices", json!([])), none.clone(), none.clone(), "lists no deferral notice");
        "zero tests" => (with("tests_run", json!(0)), none.clone(), none.clone(), "executed no tests");
        "the wrong base" => (with("base", json!(fx.candidate)), none.clone(), none.clone(), "not the pinned delivery base");
        "a nonzero exit" => (with("exit_code", json!(101)), none.clone(), none.clone(), "exited 101");
        "a lane that creates namespaces" => (valid.clone(), probe(0, ""), none.clone(), no_ns);
        "a probe that never reached the kernel" => (valid.clone(), probe(-1, "the probe could not run: No such file or directory"), none.clone(), no_ns);
        "a hand-written probe that is not Orbit's" => (valid.clone(), none.clone(), json!({ "probe": probe(1, "bwrap: setting up uid map: Permission denied") }), "hands `probe` as");
        "a hand-written count that is not the summary's" => (valid.clone(), none.clone(), json!({ "tests_run": 1 }), "hands `tests_run` as 1");
        "a command no host replays" => (with("command", json!("scripts/codeql-rust-local.sh")), none.clone(), none.clone(), "not one of the owner's validation gates");
        "a host-required criterion" => (with("command", json!("cargo test -p orbit-cli --test mcp")), none.clone(), none.clone(), "not one of the owner's validation gates");
        "a gate that records no command" => (with("command", Value::Null), none.clone(), none.clone(), "names no gate `command`");
        "a handoff that claims a coverage" => (valid.clone(), none.clone(), json!({ "coverage": "not_run" }), "unknown field `coverage`")
    };
    let refuse = |case: &str, deferral: Value, answered: &Value, probe: Value, reason: &str| {
        let host = DeliveryHost::new(&fx.repo, TaskStatus::InProgress);
        host.gate_commands(&gate);
        if !probe.is_null() {
            locked(&host.deferral_answers).insert(
                answered.as_str().unwrap().to_string(),
                serde_json::from_value(probe).unwrap(),
            );
        }
        let handoff = json!({ "summary": "done", "deferred_sandbox_validation": deferral });
        let refusal = run_implementation(&fx, &host, Some(handoff)).expect_err(case);
        assert!(
            refusal.contains("`deferred_sandbox_validation`") && refusal.contains(reason),
            "{case}: {refusal}"
        );
        assert!(
            refusal.contains("DEFERRED: agent lane sandbox cannot nest Bubblewrap:")
                && refusal.contains("the Linux owner runs natively as host sandbox tests"),
            "{case}: deferral guidance names the lane and owner route: {refusal}"
        );
        assert!(
            !host.has_artifact(TASK_ID, &format!("validation/{RUN_ID}/0.json")),
            "{case}"
        );
        assert!(
            !host.has_artifact(TASK_ID, DEFERRED_SANDBOX_ARTIFACT),
            "{case}"
        );
    };
    for (case, record, probe, handed, reason) in cases {
        let mut handoff = handoff_for(&fx, &record);
        if let Some(handed) = handed.as_object() {
            handoff.as_object_mut().unwrap().extend(handed.clone());
        }
        refuse(case, handoff, &record["probe"]["command"], probe, reason);
    }
    refuse(
        "a hand-written record that names no summary",
        valid.clone(),
        &none,
        none.clone(),
        "names no gate summary",
    );
    refuse(
        "a summary outside the scratch directory",
        json!({ "summary": "src/feature.txt" }),
        &none,
        none.clone(),
        "is not a file in the checkout's `.orbit/tmp`",
    );
    refuse(
        "a summary that escapes the checkout",
        json!({ "summary": format!(".orbit/tmp/../../../{}", fx.repo.file_name().unwrap().to_string_lossy()) }),
        &none,
        none.clone(),
        "is not a file in the checkout's `.orbit/tmp`",
    );
    assert_eq!(gate.runs(), 0, "no refused handoff reaches a replay");
}

fn claim_deferral_input(fx: &Fixture, record: Value) -> Value {
    let mut input = fx.claim_input();
    input["implementation"] = json!({"deferred_sandbox_validation": record});
    input
}

/// Replay the deferred gate before publication and pin the native pass: the pending validation replays exactly the gate once, the pin runs nothing, and the pin fields are removed from `input` afterwards.
fn claim_replay_pinned(host: &DeliveryHost, input: &mut Value, gate: &Gate, case: &str) -> Value {
    let before = gate.runs();
    let pending = action_ok(host, "claim_validate", input);
    assert_eq!(pending["replayed"], json!([gate.command()]), "{case}");
    assert_eq!(gate.runs(), before + 1, "{case}");
    input["pull_request"] = json!(PR_NUMBER);
    input["prevalidated"] = pending.clone();
    let pinned = action_ok(host, "claim_validate", input);
    assert_eq!(pinned["validation"].as_array().unwrap().len(), 2, "{case}");
    assert_eq!(gate.runs(), before + 1, "{case}: the pin runs nothing");
    let fields = input.as_object_mut().unwrap();
    fields.remove("pull_request");
    fields.remove("prevalidated");
    pending
}

fn attach_deferred(host: &DeliveryHost, record: &Value) {
    ReviewGate::attach_task_validation_log(
        host,
        TASK_ID,
        RUN_ID,
        DEFERRED_SANDBOX_ARTIFACT,
        serde_json::to_vec(&json!({"schema_version": 1, "run_id": RUN_ID, "deferred": record}))
            .unwrap(),
    )
    .unwrap();
}

/// A claimed leaf always runs its implementer, so its validation replays the gate from this attempt's output before publication, and the pin expects the replay among the results [ORB-15287].
fn a_claimed_leaf_replays_its_implementers_deferral_before_publication(sandbox: &Path) {
    let (fx, host, gate) = fx_host_gate(sandbox);
    host.ship_pr();
    let mut input = claim_deferral_input(&fx, deferral(&fx, &gate.command()));
    let pending = claim_replay_pinned(&host, &mut input, &gate, "claimed leaf");
    assert_eq!(pending["commands"], json!(["true", gate.command()]));
    gate.defers();
    let held = action_err(&host, "claim_validate", &input).to_string();
    assert!(env_failure(&held), "{held}");
    input["implementation"]["deferred_sandbox_validation"]["command"] = json!("make goldens");
    let refused = action_err(&host, "claim_validate", &input).to_string();
    assert!(
        refused.contains("not one of this host's validation gates")
            && refused.contains("from this host's configuration"),
        "[ORB-15622] the refusal names the gates it checked and their source: {refused}"
    );
}

/// A macOS implementer whose gate passed with only the Seatbelt guard's skips hands it off like a Bubblewrap deferral [ORB-15409].
fn a_documented_seatbelt_deferral_is_accepted_and_replayed_before_publication(sandbox: &Path) {
    let (fx, host, gate) = fx_host_gate(sandbox);
    let record = seatbelt_deferral(&fx, &gate.command());
    run_implementation(
        &fx,
        &host,
        Some(json!({
            "summary": "done",
            "deferred_sandbox_validation": handoff_for(&fx, &record),
        })),
    )
    .unwrap();
    let kept = host.validation_log(TASK_ID, DEFERRED_SANDBOX_ARTIFACT);
    assert_eq!(kept["deferred"], record);
    let replay = host.run_log("1.json");
    assert_eq!(replay["deferred_sandbox_replay"], true);
    assert_eq!(replay["exit_code"], 0);
    assert_eq!(gate.runs(), 1);
    host.ship_pr();
    let mut input = claim_deferral_input(&fx, record);
    claim_replay_pinned(&host, &mut input, &gate, "seatbelt");
    gate.skips_seatbelt();
    let held = action_err(&host, "claim_validate", &input).to_string();
    assert!(env_failure(&held) && held.contains(&seatbelt_notice()));
    gate.fails();
    let failed = action_err(&host, "claim_validate", &input).to_string();
    assert!(failed.contains(&gate.command()));
}

/// A macOS claimed leaf whose agent sandbox refuses to exec `ps` hands off the tests that compare against it like a nested-Seatbelt skip [ORB-15587].
fn a_macos_claimed_leafs_ps_denied_deferral_is_replayed_before_publication(sandbox: &Path) {
    let (fx, host, gate) = fx_host_gate(sandbox);
    host.ship_pr();
    host.set_os(EvidenceHostOs::Macos);
    let record = ps_deferral(&fx, &gate.command());
    let handoff = |fx: &Fixture| {
        json!({
            "summary": "done",
            "deferred_sandbox_validation": handoff_for(fx, &record),
        })
    };
    run_claimed_implementation(&fx, &host, handoff(&fx)).unwrap();
    assert_eq!(
        host.scripted_input("test_stub_commit")["implementation"]["deferred_sandbox_validation"],
        record,
        "Orbit derived the record from the gate summary and its own `ps` probe"
    );
    assert_eq!(
        host.probes().first().map(|probe| probe.0.as_str()),
        Some(PS_EXEC_PROBE)
    );
    assert!(!host.has_artifact(TASK_ID, DEFERRED_SANDBOX_ARTIFACT));
    assert_eq!(gate.runs(), 1);
    gate.fails();
    let failed = run_claimed_implementation(&fx, &host, handoff(&fx)).unwrap_err();
    assert!(failed.contains(&gate.command()) && !env_failure(&failed));
    gate.denies_ps();
    let held = run_claimed_implementation(&fx, &host, handoff(&fx)).unwrap_err();
    assert!(env_failure(&held) && held.contains(&ps_notice()));
    gate.executes();
    host.set_os(EvidenceHostOs::Linux);
    let runs = gate.runs();
    let refused = run_claimed_implementation(&fx, &host, handoff(&fx)).unwrap_err();
    assert!(
        refused.contains("`deferred_sandbox_validation`")
            && refused.contains("only a claimed leaf on macOS may defer"),
        "{refused}"
    );
    assert_eq!(gate.runs(), runs, "a refused handoff reaches no replay");
}

/// A macOS claimed leaf's broad gate prints Seatbelt skips and ps-denied deferrals together, and one record defers both once Orbit's probe of each refuses in the lane [ORB-15692].
fn a_seatbelt_and_ps_denied_deferral_is_replayed_like_a_single_sandboxs(sandbox: &Path) {
    let (fx, host, gate) = fx_host_gate(sandbox);
    host.ship_pr();
    host.set_os(EvidenceHostOs::Macos);
    let record = mixed_deferral(&fx, &gate.command());
    let handoff = json!({
        "summary": "done",
        "deferred_sandbox_validation": handoff_for(&fx, &record),
    });
    run_claimed_implementation(&fx, &host, handoff).unwrap();
    assert_eq!(
        host.scripted_input("test_stub_commit")["implementation"]["deferred_sandbox_validation"],
        record,
        "Orbit derived one record naming both sandboxes' probes"
    );
    assert_eq!(
        host.probes()
            .iter()
            .map(|probe| probe.0.as_str())
            .collect::<Vec<_>>(),
        vec![SEATBELT_APPLY_PROBE, PS_EXEC_PROBE],
        "Orbit ran each sandbox's probe in the implementer's lane"
    );
    assert_eq!(gate.runs(), 1, "the claim host replayed the gate once");
    let mut input = claim_deferral_input(&fx, record);
    claim_replay_pinned(&host, &mut input, &gate, "mixed");
    for (still, notice) in [
        (Gate::skips_seatbelt as fn(&Gate), seatbelt_notice()),
        (Gate::denies_ps, ps_notice()),
    ] {
        still(&gate);
        let held = action_err(&host, "claim_validate", &input).to_string();
        assert!(env_failure(&held) && held.contains(&notice));
    }
    let owner = DeliveryHost::new(&fx.repo, TaskStatus::InProgress);
    owner.gate_commands(&gate);
    attach_deferred(&owner, &mixed_deferral(&fx, &gate.command()));
    gate.executes();
    let runs = gate.runs();
    run_implementation(&fx, &owner, None).unwrap();
    assert_eq!(gate.runs(), runs + 1);
    gate.skips_seatbelt();
    let held = run_implementation(&fx, &owner, None).unwrap_err();
    assert!(env_failure(&held), "{held}");
}

/// Write the summary of the gate run `record` describes, as `make ci-test-affected` writes it, and return the handoff that names it [ORB-15516].
fn handoff_for(fx: &Fixture, record: &Value) -> Value {
    let mut summary = record.clone();
    let fields = summary.as_object_mut().unwrap();
    fields.remove("probe");
    fields.remove("other_probes");
    fields.insert("schema_version".to_string(), json!(1));
    fields.insert("selection".to_string(), json!({ "packages": ["fixture"] }));
    let path = fx.repo.join(GATE_SUMMARY);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, serde_json::to_vec(&summary).unwrap()).unwrap();
    let exclude = fx.repo.join(".git/info/exclude");
    fs::create_dir_all(exclude.parent().unwrap()).unwrap();
    let excluded = fs::read_to_string(&exclude).unwrap_or_default();
    if !excluded.lines().any(|line| line == "/.orbit/") {
        fs::write(&exclude, format!("{excluded}/.orbit/\n")).unwrap();
    }
    json!({ "summary": GATE_SUMMARY })
}

fn probe(command: &str, exit_code: i64, output: &str) -> Value {
    json!({"command": command, "exit_code": exit_code, "output": output})
}

fn deferral_with(
    fx: &Fixture,
    command: &str,
    tests_run: u64,
    notices: Value,
    probe: Value,
) -> Value {
    json!({"command": command, "exit_code": 0, "tests_run": tests_run, "base": fx.base_sha, "notices": notices, "probe": probe})
}

/// The accepted macOS record for this run's gate and base [ORB-15409].
fn seatbelt_deferral(fx: &Fixture, command: &str) -> Value {
    deferral_with(
        fx,
        command,
        1650,
        json!([seatbelt_notice()]),
        probe(
            SEATBELT_APPLY_PROBE,
            71,
            "sandbox-exec: sandbox_apply: Operation not permitted",
        ),
    )
}

/// The accepted macOS claimed-leaf record for ps-denied tests [ORB-15587].
fn ps_deferral(fx: &Fixture, command: &str) -> Value {
    deferral_with(
        fx,
        command,
        1650,
        json!([ps_notice()]),
        probe(
            PS_EXEC_PROBE,
            71,
            "sandbox-exec: execvp() of '/bin/ps' failed: Operation not permitted",
        ),
    )
}

/// The accepted broad-gate record printing both sandboxes' notices [ORB-15692].
fn mixed_deferral(fx: &Fixture, command: &str) -> Value {
    let mut record = seatbelt_deferral(fx, command);
    record["notices"] = json!([seatbelt_notice(), ps_notice(), seatbelt_notice()]);
    record["other_probes"] = json!([ps_deferral(fx, command)["probe"].clone()]);
    record
}

fn deferral(fx: &Fixture, command: &str) -> Value {
    deferral_with(
        fx,
        command,
        2164,
        json!([bwrap_notice()]),
        probe(
            BUBBLEWRAP_NAMESPACE_PROBE,
            1,
            "bwrap: No permissions to create new namespace",
        ),
    )
}

/// Run the shipped PR pipeline's `implement_bundle` and `validate` steps once, between scripted worktree, resume, commit and base-sync steps.
fn run_implementation(
    fx: &Fixture,
    host: &DeliveryHost,
    implementation: Option<Value>,
) -> Result<(), String> {
    run_shipped_implementation(fx, host, implementation, false)
}

/// [`run_implementation`] through the claimed PR pipeline, whose implementer runs in claimed mode and whose `validate` is the engine's own `claim_validate`, on this claim host before publication [ORB-15587].
fn run_claimed_implementation(
    fx: &Fixture,
    host: &DeliveryHost,
    implementation: Value,
) -> Result<(), String> {
    run_shipped_implementation(fx, host, Some(implementation), true)
}

fn run_shipped_implementation(
    fx: &Fixture,
    host: &DeliveryHost,
    implementation: Option<Value>,
    claimed: bool,
) -> Result<(), String> {
    let (pipeline, validate) = if claimed {
        ("task_claimed_pr_pipeline.yaml", "claim_validate")
    } else {
        ("task_pr_pipeline.yaml", "candidate_validate")
    };
    let implemented = implementation.is_some();
    host.script_all(&rows_by_name! {
        "test_stub_worktree" => (json!({"job_run_id": RUN_ID, "workspace_path": fx.repo, "base_sha": fx.base_sha}));
        "test_stub_resume_candidate" => (json!({"implement": implemented, "repair": null}));
        "test_stub_implement" => (implementation.unwrap_or(Value::Null));
        "test_stub_commit" => (json!({"skipped_no_diff_expected": false}));
        "test_stub_sync_base" => (json!({
            "base_sha": fx.base_sha, "base_ref": BASE, "rewritten": false,
        }))
    });
    let shipped = shipped_job(pipeline);
    let step = |id: &str| {
        let mut step = shipped
            .steps
            .iter()
            .find(|step| step.id == id)
            .cloned()
            .unwrap_or_else(|| panic!("the shipped PR pipeline has `{id}`"));
        step.recovery_activity = None;
        if let JobV2StepBody::Loop { loop_ } = &mut step.body {
            for nested in &mut loop_.steps {
                nested.recovery_activity = None;
            }
        }
        step
    };
    let mut job = job_asset(json!([
        stub_step("worktree"),
        stub_step("resume_candidate")
    ]));
    job.steps.push(step("implement_bundle"));
    let mut commit = stub_step("commit");
    if implemented {
        // What the commit step sees of the implementer's output.
        commit["default_input"] = json!({ "implementation": "{{ steps.implement_one.output }}" });
    }
    job.steps
        .extend(job_asset(json!([commit, stub_step("sync_base")])).steps);
    job.steps.push(step("validate"));
    let mut catalog = V2ActivityCatalog::new();
    for (name, action) in [
        ("agent_implement", "test_stub_implement"),
        (validate, validate),
    ] {
        catalog.insert(
            name.to_string(),
            ActivityV2 {
                description: format!("`{name}` in the deferral graph"),
                input_schema_json: Value::Null,
                output_schema_json: Value::Null,
                fs_profile: None,
                spec: ActivityV2Spec::Deterministic(DeterministicSpec {
                    action: action.to_string(),
                    config: Value::Null,
                }),
            },
        );
    }
    resolve_job_catalog_refs_for_execution(&mut job, &catalog).unwrap();
    run_job(host, &job)
}

fn an_implementer_blocker_keeps_the_dirty_candidate_without_a_pr(sandbox: &Path) {
    let (fx, host) = fx_host(sandbox);
    let head_before = fx.head();
    let remote_before = fx.remote_tip(BRANCH);
    fx.write_repo("src/wip.txt", "still drafting\n");
    let message = task_blocked_by_agent_message(&AgentBlocker {
        kind: "environment".to_string(),
        evidence: "the toolchain the task needs is not installed".to_string(),
        requires_os: None,
    });
    let handoff = failure_handoff_ok(
        &fx,
        &host,
        "implement_bundle",
        "task_blocked_by_agent",
        &message,
    );
    assert_eq!(handoff["decision"], "blocked_by_agent");
    assert_eq!(handoff["worktree"], fx.repo.to_string_lossy().as_ref());
    assert!(handoff["recovery"].as_str().unwrap().contains("patch"));
    assert_eq!(handoff["blocker_kind"], "environment");
    assert_eq!(handoff["head_sha"], head_before);
    assert_held_without_pr(&fx, &handoff, &remote_before, "blocker");
    assert_eq!(fx.head(), head_before, "the dirty tree is not committed");
    assert_eq!(
        fs::read_to_string(fx.repo.join("src/wip.txt")).unwrap(),
        "still drafting\n"
    );
    assert_eq!(host.status(TASK_ID), TaskStatus::Blocked);
    let (_, event, note, decision) = locked(&host.status_events).last().cloned().unwrap();
    assert_eq!(event.as_deref(), Some("task_blocked_by_agent"));
    let note = note.unwrap();
    assert!(note.contains("kind=environment") && is_task_blocked_by_agent(None, Some(&note)));
    assert_eq!(
        decision,
        Some(orbit_types::task::TaskDecision::AgentBlocked {
            blocker: AgentBlocker {
                kind: "environment".to_string(),
                evidence: "the toolchain the task needs is not installed".to_string(),
                requires_os: None,
            }
        }),
        "the blocker is recorded typed on the blocking entry"
    );
    assert_eq!(
        note,
        format!(
            "[task_blocked_by_agent] kind=environment an agent declared a blocker: run={}, \
             failed_step=implement_bundle, candidate={head_before}, branch={}; no PR was opened",
            handoff["handoff_run_id"].as_str().unwrap(),
            handoff["branch"].as_str().unwrap(),
        ),
        "the note keeps its pre-decision text for older readers"
    );
    let comments = host.comments(TASK_ID);
    assert_failure_comment(&comments.last().unwrap().message);
    assert!(comments.last().unwrap().message.contains("blocker"));
}

/// The adoption checkpoint `candidate_resume` leaves when its squash merge conflicted.
fn adopted_conflict_input(fx: &Fixture, step: &str, paths: &[&str]) -> Value {
    let mut input = failure_input(fx, step, "pipeline_step_failed", "no credential source");
    input["job_input"]["base_branch"] = json!(BASE);
    input["job_input"]["base_sync"] = json!("local");
    input["pipeline"]["sync_base"] =
        json!({"head": BRANCH, "base": BASE, "base_ref": BASE, "base_sha": fx.base_sha});
    input["pipeline"]["resume_candidate"] = json!({
        "phase": "candidate_resume",
        "outcome": "resumed_repaired",
        "implement": true,
        "repair": {"trigger": "conflict", "conflicting_paths": paths, "output": "CONFLICT"},
    });
    input
}

fn an_unresolved_adoption_conflict_is_kept_out_of_the_open_pull_request(sandbox: &Path) {
    let (fx, host) = fx_host(sandbox);
    host.publish_pr(TASK_ID);
    let published = host.task(TASK_ID).external_refs;
    let head_before = fx.head();
    let remote_before = fx.remote_tip(BRANCH);
    fx.write_repo("README.md", ADOPTION_CONFLICT);
    let handoff = action_ok(
        &host,
        "pr_failure_handoff",
        &adopted_conflict_input(&fx, "implement_one", &["README.md"]),
    );
    assert_eq!(
        handoff["decision"], "blocked_adoption_conflict",
        "{handoff}"
    );
    assert_eq!(handoff["conflicting_paths"], json!(["README.md"]));
    assert_eq!(handoff["worktree"], fx.repo.to_string_lossy().as_ref());
    assert_eq!(handoff["pull_request"], PR_NUMBER);
    assert_eq!(handoff["published"], false);
    assert_held_without_pr(&fx, &handoff, &remote_before, "adoption conflict");
    assert_eq!(
        fx.head(),
        head_before,
        "the conflict bytes are not committed"
    );
    assert_eq!(
        fs::read_to_string(fx.repo.join("README.md")).unwrap(),
        ADOPTION_CONFLICT,
        "the conflict worktree is kept exactly as found"
    );
    assert_eq!(host.task(TASK_ID).external_refs, published);
    assert_eq!(host.status(TASK_ID), TaskStatus::Blocked);
    let (_, event, note, _) = locked(&host.status_events).last().cloned().unwrap();
    assert_eq!(event.as_deref(), Some("pr_failure_handoff"));
    let note = note.unwrap();
    assert!(note.ends_with("conflicts=README.md"), "{note}");
    assert!(note.contains(&format!("#{PR_NUMBER}")), "{note}");
    let patch = handoff["retained_patch"].as_str().unwrap();
    let artifact = format!("adoption-conflict-{RUN_ID}.patch");
    assert!(patch.contains(&artifact), "{patch}");
    let saved =
        String::from_utf8(locked(&host.artifacts)[&(TASK_ID.to_string(), artifact)].clone())
            .unwrap();
    assert!(saved.contains("<<<<<<< HEAD"), "{saved}");
    let comment = host.comments(TASK_ID).last().unwrap().message.clone();
    assert!(comment.contains("`README.md`") && comment.contains("nothing was committed"));
    // A partly resolved file that still holds the markers is not published either.
    let (fx, host) = fx_host(sandbox);
    fx.write_repo("README.md", format!("edited\n{ADOPTION_CONFLICT}"));
    let partial = action_ok(
        &host,
        "pr_failure_handoff",
        &adopted_conflict_input(&fx, "validate", &["README.md"]),
    );
    assert_eq!(
        partial["decision"], "blocked_adoption_conflict",
        "{partial}"
    );
}

fn a_resolved_or_reviewed_adoption_conflict_still_publishes_normally(sandbox: &Path) {
    // The worker resolved the conflict: no marker is left to publish.
    let (fx, host) = fx_host(sandbox);
    let remote_before = fx.remote_tip(BRANCH);
    fx.write_repo("README.md", "resolved\n");
    let handoff = action_ok(
        &host,
        "pr_failure_handoff",
        &adopted_conflict_input(&fx, "validate", &["README.md"]),
    );
    assert_eq!(handoff["decision"], "blocked_failure_pr", "{handoff}");
    assert_eq!(handoff["pr_created"], true);
    assert_ne!(fx.remote_tip(BRANCH), remote_before);
    // Marker text committed as ordinary source is not an adoption conflict, so
    // a repair that leaves it unchanged and edits around it still publishes.
    let (fx, host) = fx_host(sandbox);
    fx.commit("README.md", ADOPTION_CONFLICT);
    fx.write_repo(
        "README.md",
        format!("{ADOPTION_CONFLICT}reviewed addition\n"),
    );
    let handoff = action_ok(
        &host,
        "pr_failure_handoff",
        &adopted_conflict_input(&fx, "validate", &["README.md"]),
    );
    assert_eq!(handoff["decision"], "blocked_failure_pr", "{handoff}");
    assert_eq!(handoff["pr_created"], true);
    assert_eq!(
        fx.git(&["show", &format!("{BRANCH}:README.md")]),
        format!("{ADOPTION_CONFLICT}reviewed addition")
    );
}

/// Unjudged dirty candidates are committed to a durable ref without publishing
/// a PR or changing task status. Classification remains specific to each row.
fn implementation_handoff_contracts(sandbox: &Path) {
    run_named_row(
        sandbox,
        "an_implementer_blocker_keeps_the_dirty_candidate_without_a_pr",
        an_implementer_blocker_keeps_the_dirty_candidate_without_a_pr,
    );
    run_named_row(
        sandbox,
        "an_unresolved_adoption_conflict_is_kept_out_of_the_open_pull_request",
        an_unresolved_adoption_conflict_is_kept_out_of_the_open_pull_request,
    );
    run_named_row(
        sandbox,
        "a_resolved_or_reviewed_adoption_conflict_still_publishes_normally",
        a_resolved_or_reviewed_adoption_conflict_still_publishes_normally,
    );
    for (name, step, code, contents, decision, detail) in rows_by_name! {
        "a_provider_failure_commits_the_candidate_without_a_pr_or_a_status_write" => ("implement_one", "provider_refusal", "half written\n", "held_provider_failure", Some(("provider_failure", "provider_refusal")));
        "an_upgrade_refused_reviewer_holds_the_candidate_without_blocking_the_task" => ("review", "upgrade_pending", "reviewer fix in progress\n", "held_upgrade_pending", Some(("blocker_kind", "orbit.generation_switch_pending")));
        "a_child_its_parent_stopped_waiting_for_holds_its_candidate" => ("validate", "child_timeout", "implementation under validation\n", "held_child_timeout", None);
        "an_owner_signoff_hold_commits_the_candidate_without_a_pr_or_a_status_write" => ("implement_one", "owner_signoff_required", "validated candidate\n", "held_owner_signoff", None)
    } {
        run_named_row(sandbox, name, |row| {
            let message = match code {
                // [ORB-14266] A provider refusal did not judge the candidate.
                "provider_refusal" => format!("step `implement_one`: {}", provider_failure_text(
                    ProviderFailureClass::Refusal, "codex",
                    "cli subprocess exited with code 1: codex provider refused the request: This content was flagged for possible cybersecurity risk.",
                )),
                "upgrade_pending" => {
                    let blocker = AgentBlocker {
                        kind: "orbit.generation_switch_pending".into(),
                        evidence: "upgrade admission refused: cannot record the pending generation switch: Operation not permitted (os error 1)".into(),
                        requires_os: None,
                    };
                    format!("{}\noriginal error before recovery: the review report was never recorded", blocker.step_failure_message())
                }
                // [ORB-15643] The parent stopped waiting during validation.
                "child_timeout" => "child_timeout: parent run jrun-parent stopped waiting for child run jrun-child after 14400 s".into(),
                // [ORB-23966] The implementer waits on recorded owner approval.
                "owner_signoff_required" => {
                    "The validated candidate awaits recorded owner approval.".into()
                }
                _ => unreachable!("unknown held failure {code}"),
            };
            let (fx, host) = fx_host(row);
            let head_before = fx.head();
            let remote_before = fx.remote_tip(BRANCH);
            fx.write_repo("src/wip.txt", contents);
            let handoff = failure_handoff_ok(&fx, &host, step, code, &message);
            assert_eq!(handoff["decision"], decision, "{name}: {handoff}");
            if let Some((key, value)) = detail {
                assert_eq!(handoff[key], value, "{name}: {handoff}");
            }
            if code == "provider_refusal" {
                assert_eq!(fx.git(&["show", "HEAD:src/wip.txt"]), "half written");
            }
            assert_committed_held(&fx, &host, &handoff, &head_before, &remote_before, name);
            if code == "owner_signoff_required" {
                assert_eq!(fx.git(&["show", "HEAD:src/wip.txt"]), "validated candidate");
                assert!(
                    handoff["task_spec_digest"].is_string(),
                    "{name}: the handoff records the spec digest for resume: {handoff}"
                );
                let comments = host.comments(TASK_ID);
                assert!(
                    comments.iter().any(|comment| {
                        comment.message.contains("Owner sign-off")
                            && comment.message.contains(&fx.head())
                            && comment.message.contains(BRANCH)
                            && comment.message.contains("approval is recorded")
                    }),
                    "{name}: a system comment names the held candidate and the operator's next step: {comments:?}"
                );
                assert!(
                    host.history(TASK_ID).iter().any(|entry| {
                        entry.event == orbit_types::workflow::CANDIDATE_HELD_EVENT
                            && entry.note.as_deref().is_some_and(|note| {
                                note.contains(&fx.head()) && note.contains(BRANCH)
                            })
                    }),
                    "{name}: the task history records the held candidate"
                );
            }
        });
    }
}

/// Normal child output cannot impersonate a supervisor stop [ORB-15507]. The synchronized base prints the same note but passes the command.
fn printed_supervisor_notes_remain_candidate_failures_on_both_streams(sandbox: &Path) {
    let (fx, host) = fx_host(sandbox);
    for note in [
        "process output capture limit exceeded on stderr",
        "process interrupted by signal SIGTERM",
        "process terminated with signal: 9 (SIGKILL)",
    ] {
        for redirect in ["", " >&2"] {
            let command = format!(
                "printf '%s\\n' '{note}'{redirect}; \
                 if test -f src/feature.txt; then exit 1; else exit 0; fi"
            );
            host.require_commands(&[&command]);
            for (route, input) in validation_routes(&fx) {
                let message = action_err(&host, route, &input).to_string();
                assert!(
                    !message.contains("[validation_environment]") && !baseline_red(&message),
                    "{route}: {command}: {message}"
                );
                let (log, base) = failed_validation_logs(&host, route);
                assert_eq!(log["exit_code"], 1, "{route}: {command}: {log}");
                assert_eq!(log["timed_out"], false, "{route}: {command}: {log}");
                assert_eq!(
                    log["failure_kind"], "candidate",
                    "{route}: {command}: {log}"
                );
                assert_eq!(
                    log["baseline"]["decision"], "passed",
                    "{route}: {command}: {log}"
                );
                if route == "candidate_validate" {
                    assert_eq!(base["exit_code"], 0, "the healthy base ran: {base}");
                    assert_eq!(base["base_sha"], fx.base_sha, "{base}");
                }
            }
        }
    }
    assert_eq!(fx.head(), fx.candidate);
}

fn supervisor_stops_are_environment_failures_and_never_poison_the_base_cache(sandbox: &Path) {
    // The supervisor restores and re-raises an incoming SIGTERM after cleanup. A harmless prior handler keeps this isolated fixture alive to inspect the returned classification; exec resets the caught disposition in the actual shell child.
    extern "C" fn retain_fixture_process(_signal: libc::c_int) {}
    let previous = unsafe {
        libc::signal(
            libc::SIGTERM,
            retain_fixture_process as *const () as libc::sighandler_t,
        )
    };
    assert_ne!(previous, libc::SIG_ERR);
    // Pin the supervisor, not just the command's environment: the drain may have raised this ceiling as an operational mitigation.
    unsafe { std::env::set_var("ORBIT_EXEC_OUTPUT_CAPTURE_LIMIT_BYTES", "4096") };
    // A capture stop still names the first failure before it, so a flood of one spawn failure says what failed [ORB-15870].
    let first_failure = "spawn /tmp/orbit-build/debug/orbit: No such file or directory";
    for (index, (stop, cause)) in [
        (
            "printf '%s\\n' \"thread 'spawns_orbit' (7) panicked at tests/cli.rs:4:29:\" \
             'spawn /tmp/orbit-build/debug/orbit: No such file or directory (os error 2)' >&2\n\
             printf '%8192s' '' >&2",
            "process output capture limit exceeded on stderr",
        ),
        ("kill -KILL $$", "process terminated with"),
        (
            "kill -TERM $PPID; sleep 60",
            "process interrupted by signal SIGTERM",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        for base_only in [false, true] {
            let root = sandbox.join(format!("stop-{index}-{base_only}"));
            fs::create_dir_all(&root).unwrap();
            let runs = root.join("runs");
            let mut fx = Fixture::new(&root);
            fx.commit_on_base(
                "stop.sh",
                &format!("#!/bin/sh\necho ran >> '{}'\n{stop}\n", runs.display()),
            );
            fx.rebase_candidate();
            let candidate = if base_only {
                fx.commit(
                    "stop.sh",
                    &format!("#!/bin/sh\necho ran >> '{}'\nexit 137\n", runs.display()),
                )
            } else {
                fx.candidate.clone()
            };
            let host = DeliveryHost::new(&fx.repo, TaskStatus::InProgress);
            host.require_commands(&["exec sh stop.sh"]);
            for attempt in 1..=2 {
                let message =
                    action_err(&host, "candidate_validate", &fx.validate_input()).to_string();
                assert!(message.contains("[validation_environment]") && message.contains(cause));
                assert_eq!(message.contains(first_failure), index == 0 && !base_only);
                assert!(!baseline_red(&message), "{message}");
                let log = host.run_log("0.json");
                assert_eq!(log["failure_kind"], "environment", "{log}");
                if base_only {
                    assert_eq!(log["baseline"]["decision"], "inconclusive", "{log}");
                    assert_eq!(log["baseline"]["cached"], false, "{log}");
                } else {
                    assert!(log["baseline"].is_null());
                }
                assert_eq!(
                    fs::read_to_string(&runs).unwrap().lines().count(),
                    attempt * if base_only { 2 } else { 1 },
                    "a stopped base must rerun instead of answering from a poisoned cache"
                );
            }
            assert_eq!(fx.head(), candidate, "validation preserves the candidate");
        }
    }
}

fn a_required_command_red_on_the_base_holds_the_task_without_a_pr(sandbox: &Path) {
    let runs = sandbox.join("lint-runs");
    let fx = Fixture::with_red_lint(sandbox, &runs);
    let host = DeliveryHost::new(&fx.repo, TaskStatus::InProgress);
    host.require_commands(&[RED_LINT]);
    let remote_before = fx.remote_tip(BRANCH);
    let mut input = fx.validate_input();
    input["base_ref"] = json!(BASE);
    let results = std::thread::scope(|scope| {
        let first = scope.spawn(|| action(&host, "candidate_validate", &input));
        let second = scope.spawn(|| action(&host, "candidate_validate", &input));
        [first.join().unwrap(), second.join().unwrap()]
    });
    let messages = results
        .into_iter()
        .map(|result| result.unwrap_err().to_string())
        .collect::<Vec<_>>();
    for message in &messages {
        assert!(baseline_red(message));
    }
    assert_eq!(fs::read_to_string(&runs).unwrap().lines().count(), 3);
    let hold = BaselineRedHold::from_text(&messages[0]).unwrap();
    assert_eq!(
        hold.failures.identities,
        ["README.md:1:1: error: lint is red"]
    );
    assert!(
        hold.failures
            .tail
            .iter()
            .all(|line| !line.starts_with("Required validation PATH=")),
        "{hold:?}"
    );
    assert!(
        messages[0].contains("failing:") && messages[0].contains("lint is red"),
        "the failure names what fails on the base: {}",
        messages[0]
    );
    assert_eq!(
        hold,
        BaselineRedHold {
            base_ref: BASE.to_string(),
            base_sha: fx.base_sha.clone(),
            command: RED_LINT.to_string(),
            run_id: RUN_ID.to_string(),
            selection: None,
            failures: hold.failures.clone(),
        }
    );
    let log = host.run_log("0.json");
    assert_eq!(log["exit_code"], 2);
    assert_eq!(log["failure_kind"], "baseline_red");
    assert_eq!(log["baseline"]["decision"], "failed");
    assert_eq!(log["baseline"]["exit_code"], 2);
    let base_log = host.run_log("0.baseline.json");
    assert_eq!(base_log["base_sha"], fx.base_sha.as_str());
    assert_eq!(base_log["passed"], false);
    assert!(
        base_log["output"]
            .as_str()
            .is_some_and(|output| output.contains("error: lint is red")),
        "{base_log}"
    );
    let handoff = failure_handoff_ok(&fx, &host, "validate", "baseline_red", &messages[0]);
    assert_eq!(handoff["decision"], "held_baseline_red");
    assert_held_without_pr(&fx, &handoff, &remote_before, "baseline-red");
    assert_eq!(fx.head(), fx.candidate, "the candidate is kept");
    assert_eq!(host.status(TASK_ID), TaskStatus::Backlog);
    let (_, event, note, _) = locked(&host.status_events).last().cloned().unwrap();
    assert_eq!(event.as_deref(), Some(BASELINE_RED_HOLD_EVENT));
    assert_eq!(
        note.as_deref().and_then(BaselineRedHold::from_text),
        Some(hold.clone())
    );
    match baseline_hold_status(&host, &fx.repo, &hold) {
        BaselineHoldStatus::Holding(reason) => assert!(
            reason.contains("lint is red"),
            "the verdict names what fails on the base: {reason}"
        ),
        lifted => panic!("the base ref still points at the red commit: {lifted:?}"),
    }
    fx.commit_on_base("Makefile", "ci-lint:\n\t@echo lint-ok\n");
    assert!(
        matches!(
            baseline_hold_status(&host, &fx.repo, &hold),
            BaselineHoldStatus::Lifted(_)
        ),
        "the base moved to a commit where the command passes"
    );
}

fn named_tests(tests: &[&str]) -> Vec<String> {
    tests
        .iter()
        .map(|test| format!("test orbit-core::runtime {test}"))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// Both validation routes retain the same candidate/base failure identities and
/// reproduction decision; the claimed route keeps them under its claim namespace.
fn assert_known_red_refusal(
    host: &DeliveryHost,
    route: &str,
    case: &str,
    base: &[&str],
    candidate: Option<&[&str]>,
    held: bool,
) {
    let (log, baseline) = failed_validation_logs(host, route);
    assert_eq!(
        log["failure_kind"],
        if held { "baseline_red" } else { "candidate" },
        "{route}/{case}"
    );
    assert_eq!(log["baseline_reproduces"], held, "{route}/{case}");
    assert_eq!(
        log["failures"],
        json!(named_tests(candidate.unwrap_or(base))),
        "{route}/{case}"
    );
    assert_eq!(
        baseline["failures"],
        json!(
            named_tests(base)
                .into_iter()
                .chain(base.first().map(|test| format!("test {test}")))
                .collect::<Vec<_>>()
        ),
        "{route}/{case}"
    );
    let baseline_path = if route == "candidate_validate" {
        format!("validation/{RUN_ID}/0.baseline.json")
    } else {
        "validation/claim-landing/0.baseline.json".into()
    };
    assert_eq!(log["baseline"]["log"], baseline_path, "{route}/{case}");
}

/// [ORB-15375] A candidate whose failing tests all fail on a red base — the same tests, or some of them — introduced none of them: validation passes as `passed_with_known_red`, and the run's output, the log, the task's history and the pull request name the known-red tests.
fn a_candidate_failing_only_known_red_tests_proceeds_and_records_them(sandbox: &Path) {
    let mut legacy_history = false;
    for &(case, base, candidate_tests, known_red) in KNOWN_RED_CASES {
        let fx = Fixture::with_red_tests(sandbox, base, candidate_tests);
        let host = DeliveryHost::new(&fx.repo, TaskStatus::InProgress);
        host.require_commands(&[RED_TESTS]);
        let mut input = fx.validate_input();
        input["base_ref"] = json!(BASE);
        let outcome = action(&host, "candidate_validate", &input);
        let log = host.run_log("0.json");
        let recorded = host
            .history(TASK_ID)
            .into_iter()
            .filter(|entry| entry.event == KNOWN_RED_VALIDATION_EVENT)
            .map(|entry| match entry.decision {
                Some(TaskDecision::KnownRedValidation(known)) => {
                    assert!(
                        entry
                            .note
                            .as_deref()
                            .is_some_and(|note| note.starts_with(&known.text(""))),
                        "{case}: the note still carries the record: {:?}",
                        entry.note
                    );
                    known
                }
                other => panic!("{case}: the known red is a typed decision: {other:?}"),
            })
            .collect::<Vec<_>>();
        let Some(known_red) = known_red else {
            let message = outcome
                .expect_err(&format!("{case}: candidate failures need repair"))
                .to_string();
            let held = case == "both-unknown";
            assert_eq!(baseline_red(&message), held, "{case}: {message}");
            assert_known_red_refusal(
                &host,
                "candidate_validate",
                case,
                base,
                candidate_tests,
                held,
            );
            assert!(recorded.is_empty(), "{case}: {recorded:?}");
            continue;
        };
        let output = outcome.unwrap_or_else(|error| panic!("{case}: {error}"));
        assert_eq!(output["decision"], "passed_with_known_red", "{case}");
        assert_eq!(output["commands"], json!([]), "{case}");
        let record = KnownRedValidation {
            command: RED_TESTS.to_string(),
            base_sha: fx.base_sha.clone(),
            tested_head: fx.candidate.clone(),
            run_id: RUN_ID.to_string(),
            failures: recorded[0].failures.clone(),
        };
        assert_eq!(record.failures.identities, named_tests(known_red), "{case}");
        assert_eq!(output["known_red"], json!([record]), "{case}");
        assert_eq!(log["failure_kind"], "known_red", "{case}");
        assert_eq!(
            log["known_red"]["identities"],
            json!(named_tests(known_red)),
            "{case}"
        );
        assert_eq!(recorded, vec![record], "{case}");
        // Every other case reads history an older binary wrote: the record in the note alone, which `pr_open` still lists.
        legacy_history = !legacy_history;
        if legacy_history {
            for entry in locked(&host.history).values_mut().flatten() {
                entry.decision = None;
            }
        }
        action(
            &host,
            "pr_open",
            &fx.open_input(&fx.candidate, &fx.base_sha),
        )
        .unwrap_or_else(|error| panic!("{case}: open the PR: {error}"));
        let body = fx.forge_state("pr-body").unwrap();
        assert!(body.contains("## Known-red validation"), "{case}: {body}");
        assert!(
            body.contains(&format!("`{RED_TESTS}` fails on base `{}`", fx.base_sha)),
            "{case}: {body}"
        );
        for test in known_red {
            assert!(
                body.contains(&format!("`orbit-core::runtime {test}`")),
                "{case}: {body}"
            );
        }
    }
}

/// [ORB-15548] Shared failed tests do not waive unexecuted host coverage.
fn known_red_coverage_rows(test: &str, selected: &[&str]) {
    isolated(test, |sandbox| {
        let base = ["suite::broken", "suite::flaky"];
        let (su, ss) = (Some("sandbox_unavailable"), Some("self_skipped"));
        let s = |text: &str| Some(text.to_string());
        let cases = rows_by_name! {
            "bubblewrap" => (Some(bwrap_notice()), false, false, Some(3), su);
            "seatbelt" => (Some(seatbelt_notice()), false, false, Some(3), su);
            "deferred" => (s("DEFERRED: sandbox fixture did not run"), false, false, Some(3), ss);
            "skip" => (s("SKIP: sandbox fixture did not run"), false, false, Some(3), ss);
            "skipping-colon" => (s("skipping: sandbox fixture"), false, false, Some(3), ss);
            "skipping-space" => (s("skipping sandbox fixture"), false, false, Some(3), ss);
            "raw-refusal" => (s("bwrap: No permissions to create new namespace"), false, false, Some(3), su);
            "dropped-deferral" => (Some(bwrap_notice()), true, false, Some(3), su);
            "dropped-skip" => (s("SKIP: sandbox fixture did not run"), true, false, Some(3), ss);
            "replay-with-notice" => (Some(bwrap_notice()), false, true, Some(3), su);
            "replay-zero-tests" => (None, false, true, Some(0), None);
            "replay-missing-count" => (None, false, true, None, None);
            "replay-missing-tool" => (None, false, true, None, None);
            "replay-executed" => (None, false, true, Some(3), None)
        };
        for (case, notice, dropped, replay, tests_run, reason) in
            cases.into_iter().filter(|row| selected.contains(&row.0))
        {
            let fx = Fixture::with_red_tests(sandbox, &base, Some(&base));
            let padding = if dropped {
                "padding line that names no failure\n".repeat(8 * 1024)
            } else {
                String::new()
            };
            // Alternate complete stdout and stderr, including notices in the dropped middle, without depending on sandbox availability.
            let stream = if case == "skip" || dropped {
                ""
            } else {
                " >&2"
            };
            let notice_script = if dropped {
                "cat failing.txt\n".to_string()
            } else {
                notice.as_ref().map_or_else(String::new, |notice| {
                    format!("printf '%s\\n' '{notice}'{stream}\n")
                })
            };
            if dropped {
                fx.commit(
                    "failing.txt",
                    &format!("{padding}{}\n{padding}", notice.as_ref().unwrap()),
                );
            }
            let gate = Gate::new(sandbox);
            gate.set(&format!(
                "{notice_script}{}\n{}\nexit 2",
                nextest_failures(&base)
                    .lines()
                    .map(|line| format!("echo '{line}'\n"))
                    .collect::<String>(),
                tests_run.map_or_else(String::new, |count| {
                    if case == "replay-executed" {
                        format!(
                            "selection=\"$ORBIT_VALIDATION_SELECTION\"; [ -n \"$selection\" ] || selection='{{\"packages\":[\"fixture\"]}}'; \
                             printf '{{\"schema_version\":1,\"selection\":%s,\"tests_run\":{count},\"executed_tests\":[\"orbit-core::runtime suite::broken\",\"orbit-core::runtime suite::flaky\"]}}' \
                             \"$selection\" > \"$ORBIT_VALIDATION_SUMMARY\""
                        )
                    } else {
                        reported_tests(count)
                    }
                }),
            ));
            if case == "replay-missing-tool" {
                gate.set(&format!(
                    "'{}'",
                    sandbox.join("missing-required-tool").display()
                ));
            }
            let command = gate.command();
            let host = DeliveryHost::new(&fx.repo, TaskStatus::InProgress);
            host.require_commands(&[&command]);
            let record = deferral(&fx, &command);
            if replay {
                attach_deferred(&host, &record);
            }
            let outcome = action(&host, "candidate_validate", &fx.validate_input());
            let log = host.run_log("0.json");
            assert_eq!(
                log["exit_code"],
                if case == "replay-missing-tool" {
                    127
                } else {
                    2
                },
                "{case}"
            );
            assert_eq!(log["deferred_sandbox_replay"], replay, "{case}");
            let mut claim_input = fx.claim_input();
            if replay {
                claim_input["implementation"] = json!({ "deferred_sandbox_validation": record });
            }
            let claim = action(&host, "claim_validate", &claim_input);
            if notice.is_none() && tests_run == Some(3) {
                assert_eq!(
                    outcome.unwrap()["decision"],
                    "passed_with_known_red",
                    "{case}"
                );
                assert_eq!(
                    claim.unwrap()["decision"],
                    "passed_with_known_red",
                    "{case}"
                );
                continue;
            }
            let failure = outcome
                .expect_err(&format!("{case}: unresolved coverage is refused"))
                .to_string();
            let claim_failure = claim
                .expect_err(&format!("{case}: claimed coverage is refused"))
                .to_string();
            if let Some(reason) = reason {
                assert!(baseline_red(&failure), "{case}: {failure}");
                assert!(baseline_red(&claim_failure), "{case}: {claim_failure}");
                assert_eq!(log["host_output_refusal"]["reason"], reason, "{case}");
                assert_eq!(
                    log["host_output_refusal"]["detail"],
                    notice.as_deref().unwrap(),
                    "{case}"
                );
                let claim_log = host.claim_log("validation/claim-landing/0.failed.json");
                assert_eq!(
                    claim_log["host_output_refusal"], log["host_output_refusal"],
                    "{case}"
                );
                if dropped {
                    let captured = log["output"].as_str().unwrap();
                    assert!(
                        captured.contains("truncated")
                            && !captured.contains(notice.as_deref().unwrap()),
                        "{case}: the retained refusal comes from the dropped middle"
                    );
                }
            } else if case == "replay-missing-tool" {
                assert!(env_failure(&failure), "{case}: {failure}");
                assert!(env_failure(&claim_failure), "{case}: {claim_failure}");
                assert_eq!(log["failure_kind"], "environment", "{case}");
            } else {
                assert!(failure.contains("replayed nothing"), "{case}: {failure}");
                assert!(
                    claim_failure.contains("replayed nothing"),
                    "{case}: {claim_failure}"
                );
            }
            assert!(log["known_red"].is_null(), "{case}: no known-red admission");
            assert!(
                host.history(TASK_ID)
                    .iter()
                    .all(|entry| entry.event != KNOWN_RED_VALIDATION_EVENT),
                "{case}: no known-red history"
            );
            assert!(host.handoffs().is_empty(), "{case}");
        }
    });
}

/// [ORB-15427] A claimed leaf applies the owner's known-red rule.
fn claimed_known_red_rows(test: &str, selected: &[&str]) {
    isolated(test, |sandbox| {
        for &(case, base, candidate_tests, known_red) in KNOWN_RED_CASES
            .iter()
            .filter(|row| selected.contains(&row.0))
        {
            let fx = Fixture::with_red_tests(sandbox, base, candidate_tests);
            let host = DeliveryHost::new(&fx.repo, TaskStatus::InProgress);
            host.require_commands(&[RED_TESTS]);
            let mut input = fx.claim_input();
            let outcome = action(&host, "claim_validate", &input);
            // The owner's own base run, not the one the leaf cached.
            let cache =
                PathBuf::from(fx.git(&["rev-parse", "--git-common-dir"])).join("orbit-baseline");
            let owner_check = |base_sha: &str, failures: &BTreeSet<String>| {
                if cache.exists() {
                    fs::remove_dir_all(&cache).unwrap();
                }
                verify_claimed_known_red(
                    &host,
                    &fx.repo,
                    &ClaimedKnownRed {
                        base_branch: BASE,
                        base_sync: BaseSyncMode::Local,
                        base_sha,
                        command: RED_TESTS,
                        selection: None,
                        // make's status for the recipe's failure
                        exit_code: 2,
                        failures,
                    },
                    std::time::Instant::now() + Duration::from_secs(120),
                )
            };
            let Some(known_red) = known_red else {
                let message = outcome
                    .expect_err(&format!("{case}: candidate failures need repair"))
                    .to_string();
                assert!(
                    !baseline_red(&message) && !message.contains("failed identically"),
                    "different or unknown failures cannot hold for a red base: {case}: {message}"
                );
                assert!(host.handoffs().is_empty(), "{case}");
                assert_known_red_refusal(
                    &host,
                    "claim_validate",
                    case,
                    base,
                    candidate_tests,
                    false,
                );
                let claimed = named_tests(candidate_tests.unwrap()).into_iter().collect();
                let refusal = owner_check(&fx.base_sha, &claimed)
                    .expect_err(&format!("{case}: the owner refuses the report"));
                assert!(
                    matches!(&refusal, KnownRedUnconfirmed::Contradicted(reason)
                            if reason.contains("does not fail `test orbit-core::runtime")),
                    "{case}: the owner's base run contradicts it: {refusal:?}"
                );
                continue;
            };
            let output = outcome.unwrap_or_else(|error| panic!("{case}: {error}"));
            assert_eq!(output["decision"], "passed_with_known_red", "{case}");
            assert_eq!(output["commands"], json!([]), "{case}");
            let records: Vec<KnownRedValidation> =
                serde_json::from_value(output["known_red"].clone()).unwrap();
            assert_eq!(records.len(), 1, "{case}: {records:?}");
            assert_eq!(records[0].command, RED_TESTS, "{case}");
            assert_eq!(records[0].base_sha, fx.base_sha, "{case}");
            assert_eq!(records[0].tested_head, fx.candidate, "{case}");
            assert_eq!(
                records[0].failures.identities,
                named_tests(known_red),
                "{case}"
            );
            let path = "validation/claim-landing/0.json";
            let log: HandoffValidationLog =
                serde_json::from_slice(&locked(&host.claim_log_contents)[path]).unwrap();
            assert_eq!(log.exit_code, 2, "{case}: the log keeps the exit status");
            let report = log.known_red.unwrap();
            assert_eq!(report.base_sha, fx.base_sha, "{case}");
            assert!(
                named_tests(known_red)
                    .iter()
                    .all(|test| report.failures.contains(test)),
                "{case}: {report:?}"
            );
            assert_eq!(
                owner_check(&fx.base_sha, &report.failures),
                Ok(report.failures.clone()),
                "{case}: the owner's base run fails every reported test"
            );
            // A base off the owner's own base branch is no base: here the candidate itself, which fails the same tests. Nothing runs.
            let off_base = owner_check(&fx.candidate, &report.failures)
                .expect_err(&format!("{case}: a base off the owner's branch is refused"));
            assert!(
                matches!(&off_base, KnownRedUnconfirmed::Inconclusive(reason)
                if reason.contains(&format!(
                    "base {} is not in the history of this owner's {BASE}",
                    fx.candidate
                ))),
                "{case}: nothing ran, so nothing is contradicted: {off_base:?}"
            );
            assert!(!cache.exists(), "{case}: the owner ran nothing");
            // Before publication the results carry the report, and the pin attaches the same log for the published candidate.
            host.ship_pr();
            locked(&host.claim_log_contents).clear();
            let pending = action(&host, "claim_validate", &input)
                .unwrap_or_else(|error| panic!("{case}: validate before push: {error}"));
            assert_eq!(pending["publication"], "pending", "{case}");
            assert_eq!(pending["decision"], "passed_with_known_red", "{case}");
            assert_eq!(pending["known_red"], output["known_red"], "{case}");
            action(&host, "pr_open", &{
                let mut open = fx.open_input(&fx.candidate, &fx.base_sha);
                open["claim_validation"] = pending.clone();
                open
            })
            .unwrap_or_else(|error| panic!("{case}: open the PR: {error}"));
            let body = fx.forge_state("pr-body").unwrap();
            assert!(body.contains("## Known-red validation"), "{case}: {body}");
            for test in known_red {
                assert!(
                    body.contains(&format!("`orbit-core::runtime {test}`")),
                    "{case}: {body}"
                );
            }
            input["pull_request"] = json!(PR_NUMBER);
            input["prevalidated"] = pending;
            let pinned = action(&host, "claim_validate", &input)
                .unwrap_or_else(|error| panic!("{case}: pin: {error}"));
            assert_eq!(pinned["decision"], "passed_with_known_red", "{case}");
            let pinned_log: HandoffValidationLog =
                serde_json::from_slice(&locked(&host.claim_log_contents)[path]).unwrap();
            assert_eq!(pinned_log.exit_code, 2, "{case}");
            assert_eq!(pinned_log.known_red, Some(report), "{case}");
        }
    });
}

/// [ORB-15375] Captured output keeps only a head and a tail, so a failure in the middle of a long run never reaches the log.
fn a_failure_only_the_truncated_middle_names_still_requires_candidate_repair(sandbox: &Path) {
    let base = ["suite::broken", "suite::flaky"];
    let fx = Fixture::with_red_tests(sandbox, &base, Some(&base));
    // About 590 KB: past the 256 KiB recorded budget, under the 1 MiB supervisor capture limit that stops a run as an environment failure.
    let padding = "padding line that names no failure\n".repeat(8 * 1024);
    let middle_failure = format!(
        "{}--- STDOUT: orbit-core::runtime suite::added ---\n\
         scenario completion1335: cancellation during nested execution\n\
         --- STDERR: orbit-core::runtime suite::added ---\n\
         thread 'suite::added' panicked at fixture.rs:1335:9:\n\
         nested assertion failed: child completion must retain its cause\n\
         left: cancelled\nright: completed\n\
         PASS [   0.001s] orbit-core::runtime unrelated\n",
        nextest_failures(&["suite::added"])
    );
    let candidate = fx.commit(
        "failing.txt",
        &format!(
            "{}{padding}{middle_failure}{padding}{}",
            nextest_failures(&base[..1]),
            nextest_failures(&base[1..]),
        ),
    );
    let host = DeliveryHost::new(&fx.repo, TaskStatus::InProgress);
    host.require_commands(&[RED_TESTS]);
    let message = action_err(&host, "candidate_validate", &fx.validate_input()).to_string();
    assert!(!baseline_red(&message), "{message}");
    let log = host.run_log("0.json");
    assert_eq!(log["tested_head"], candidate.as_str());
    let captured = log["output"].as_str().unwrap_or_default();
    assert!(captured.contains("truncated") && captured.len() <= 256 * 1024 + 1024);
    for detail in [
        "suite::added",
        "scenario completion1335",
        "nested assertion failed: child completion must retain its cause",
        "left: cancelled",
        "right: completed",
    ] {
        assert!(captured.contains(detail), "middle failure lost {detail}");
    }
    assert_eq!(log["base_sha"], fx.base_sha);
    let claim_input = json!({
        "workspace_path": fx.repo,
        "base_sync": "local",
        "base_sha": fx.base_sha,
    });
    let message = action_err(&host, "claim_validate", &claim_input).to_string();
    assert!(!baseline_red(&message), "{message}");
    let logs = locked(&host.claim_log_contents);
    let claim: Value =
        serde_json::from_slice(&logs["validation/claim-landing/0.failed.json"]).unwrap();
    assert_eq!(claim["tested_head"], candidate.as_str());
    assert_eq!(claim["base_sha"], fx.base_sha);
    assert_eq!(claim["failure_kind"], log["failure_kind"]);
    assert_eq!(claim["failures"], log["failures"]);
    assert_eq!(claim["output"], log["output"]);
    drop(logs);
    assert!(log["baseline"]["log"].as_str().is_some());
    assert_eq!(log["failure_kind"], "candidate");
    assert!(
        log["failures"]
            .as_array()
            .unwrap()
            .contains(&json!("test orbit-core::runtime suite::added"))
    );
    assert!(
        host.history(TASK_ID)
            .iter()
            .all(|entry| entry.event != KNOWN_RED_VALIDATION_EVENT)
    );
}

fn a_red_base_during_pr_revalidation_holds_the_task(sandbox: &Path) {
    let runs = sandbox.join("lint-runs");
    let fx = Fixture::with_red_lint(sandbox, &runs);
    let host = DeliveryHost::new(&fx.repo, TaskStatus::InProgress);
    host.require_commands(&[RED_LINT]);
    host.publish_pr(TASK_ID);
    host.set_status(TASK_ID, TaskStatus::Review);
    let remote_before = fx.remote_tip(BRANCH);
    let hold = BaselineRedHold {
        base_ref: BASE.to_string(),
        base_sha: fx.base_sha.clone(),
        command: RED_LINT.to_string(),
        run_id: RUN_ID.to_string(),
        selection: None,
        failures: Default::default(),
    };
    let diagnostic = hold.text("the rebased candidate shares the base failure");
    let handoff = failure_handoff_ok(
        &fx,
        &host,
        "re_review_validate",
        "baseline_red",
        &diagnostic,
    );
    assert_eq!(handoff["decision"], "held_baseline_red");
    assert_eq!(handoff["pr_created"], false);
    assert_eq!(host.status(TASK_ID), TaskStatus::Backlog);
    assert_eq!(fx.remote_tip(BRANCH), remote_before);
    let (_, event, note, _) = locked(&host.status_events).last().cloned().unwrap();
    assert_eq!(event.as_deref(), Some(BASELINE_RED_HOLD_EVENT));
    assert_eq!(
        note.as_deref().and_then(BaselineRedHold::from_text),
        Some(hold.clone())
    );
    assert_failure_comment(&host.comments(TASK_ID).last().unwrap().message);
    assert!(
        note.unwrap()
            .contains(&format!("existing PR #{PR_NUMBER} remains"))
    );
    fx.commit_on_base("Makefile", "ci-lint:\n\t@echo lint-ok\n");
    assert!(matches!(
        baseline_hold_status(&host, &fx.repo, &hold),
        BaselineHoldStatus::Lifted(_)
    ));
}

fn a_network_flake_is_rerun_before_the_candidate_is_judged(sandbox: &Path) {
    let (fx, host) = fx_host(sandbox);
    let attempts = sandbox.join("attempts");
    let flaky = format!(
        "echo try >> '{0}'; [ $(wc -l < '{0}') -gt 1 ] || \
         {{ echo 'curl: (6) Could not resolve host: forge.invalid' >&2; exit 6; }}",
        attempts.display()
    );
    host.require_commands(&[&flaky]);
    let validated = validate_ok(&fx, &host);
    assert_eq!(validated["decision"], "passed");
    assert_eq!(fs::read_to_string(&attempts).unwrap().lines().count(), 2);
    let log = host.run_log("0.json");
    assert_eq!(log["network_retries"], 1);
    assert_eq!(log["exit_code"], 0);
    // Only the candidate has src/feature.txt, so the base passes.
    let offline = sandbox.join("offline");
    let down = format!(
        "test ! -e src/feature.txt || {{ echo try >> '{}'; \
         echo 'curl: (7) Failed to connect to forge.invalid port 443' >&2; exit 7; }}",
        offline.display()
    );
    host.require_commands(&[&down]);
    let message = validate_err(&fx, &host);
    assert!(!baseline_red(&message), "{message}");
    assert!(message.contains("[transient_failure]"), "{message}");
    assert_eq!(fs::read_to_string(&offline).unwrap().lines().count(), 3);
    let log = host.run_log("0.json");
    assert_eq!(log["network_retries"], 2);
    assert_eq!(log["failure_kind"], "transient");
    assert_eq!(log["baseline"]["decision"], "passed");
}

fn network_inconclusive_candidate_with_stopped_base_reports_environment(sandbox: &Path) {
    let (fx, host) = fx_host(sandbox);
    let stopped_base = "if test -e src/feature.txt; then \
         echo 'curl: (6) Could not resolve host: forge.invalid' >&2; exit 6; \
         else kill -KILL $$; fi";
    host.require_commands(&[stopped_base]);
    for (route, input) in validation_routes(&fx) {
        let message = action_err(&host, route, &input).to_string();
        assert!(
            is_validation_environment_failure(None, Some(&message)),
            "{route}: {message}"
        );
        assert_eq!(
            ClaimFailureClass::of_step_failure(None, Some(&message)),
            Some(ClaimFailureClass::Environment),
            "{route}: {message}"
        );
        assert!(
            !message.contains("[transient_failure]") && !baseline_red(&message),
            "{route}: {message}"
        );
        assert!(
            message.contains("was stopped")
                && message.contains("process terminated with")
                && message.contains("Could not reach the network after 2 retries")
                && message.contains("curl: (6) Could not resolve host: forge.invalid"),
            "{route}: step diagnostic must identify both observations: {message}"
        );
        let (log, base) = failed_validation_logs(&host, route);
        assert_eq!(log["failure_kind"], "environment", "{route}: {log}");
        assert_eq!(log["network_retries"], 2, "{route}: {log}");
        assert_eq!(
            log["network_evidence"], "curl: (6) Could not resolve host: forge.invalid",
            "{route}: {log}"
        );
        assert_eq!(
            log["baseline"]["decision"], "inconclusive",
            "{route}: {log}"
        );
        assert_eq!(log["baseline"]["cached"], false, "{route}: {log}");
        assert!(
            log["baseline"]["reason"]
                .as_str()
                .is_some_and(|reason| reason.contains("[validation_environment]")
                    && reason.contains("was stopped")),
            "{route}: {log}"
        );
        assert!(
            base["inconclusive"]
                .as_str()
                .is_some_and(|reason| reason.contains("[validation_environment]")),
            "{route}: {base}"
        );
    }

    let healthy_base = "if test -e src/feature.txt; then \
         echo 'curl: (6) Could not resolve host: forge.invalid' >&2; exit 6; \
         else exit 0; fi";
    host.require_commands(&[healthy_base]);
    for (route, input) in validation_routes(&fx) {
        let message = action_err(&host, route, &input).to_string();
        assert_eq!(
            ClaimFailureClass::of_step_failure(None, Some(&message)),
            Some(ClaimFailureClass::Transient),
            "{route}: {message}"
        );
        assert!(
            !is_validation_environment_failure(None, Some(&message)) && !baseline_red(&message),
            "{route}: {message}"
        );
        assert!(
            message.contains("Could not reach the network after 2 retries")
                && message.contains("curl: (6) Could not resolve host: forge.invalid"),
            "{route}: {message}"
        );
        let (log, _base) = failed_validation_logs(&host, route);
        assert_eq!(log["failure_kind"], "transient", "{route}: {log}");
        assert_eq!(log["network_retries"], 2, "{route}: {log}");
        assert_eq!(
            log["network_evidence"], "curl: (6) Could not resolve host: forge.invalid",
            "{route}: {log}"
        );
        assert_eq!(log["baseline"]["decision"], "passed", "{route}: {log}");
    }
}

fn a_claimed_candidate_on_a_red_base_fails_typed_with_both_logs(sandbox: &Path) {
    let fx = Fixture::with_red_lint(sandbox, &sandbox.join("lint-runs"));
    let host = DeliveryHost::new(&fx.repo, TaskStatus::InProgress);
    host.require_commands(&[RED_LINT]);
    let input = fx.claim_input();
    let error = action_err(&host, "claim_validate", &input);
    let message = error.to_string();
    let hold = BaselineRedHold::from_text(&message).unwrap();
    assert_eq!(hold.base_ref, BASE);
    assert_eq!(hold.base_sha, fx.base_sha);
    assert_eq!(hold.command, RED_LINT);
    assert_eq!(
        *locked(&host.claim_logs),
        [
            "validation/claim-landing/0.failed.json",
            "validation/claim-landing/0.baseline.json"
        ]
    );
    assert!(host.handoffs().is_empty());
}

/// [ORB-14257] A claimed leaf's required command that still cannot reach the network after its reruns, on a base that passes, says nothing about the candidate: it fails typed `transient`, so the leaf releases its claim instead of blocking the task, and the owner is still sent both logs.
fn a_claimed_candidate_that_cannot_reach_the_network_fails_transient(sandbox: &Path) {
    let (fx, host) = fx_host(sandbox);
    // Only the candidate has src/feature.txt, so the base passes.
    host.require_commands(&["test ! -e src/feature.txt || \
         { echo 'curl: (6) Could not resolve host: forge.invalid' >&2; exit 6; }"]);
    let input = fx.claim_input();
    let error = action_err(&host, "claim_validate", &input);
    let message = error.to_string();
    assert_eq!(
        ClaimFailureClass::of_step_failure(None, Some(&message)),
        Some(ClaimFailureClass::Transient),
        "{message}"
    );
    assert!(!baseline_red(&message), "{message}");
    assert_eq!(
        *locked(&host.claim_logs),
        [
            "validation/claim-landing/0.failed.json",
            "validation/claim-landing/0.baseline.json"
        ]
    );
    assert!(host.handoffs().is_empty());
}

fn a_pr_claim_validates_before_publication_and_pins_after_it(sandbox: &Path) {
    let (fx, host) = fx_host(sandbox);
    host.ship_pr();
    let runs = sandbox.join("runs");
    let command = format!("echo ran >> '{}'; echo suite-ok", runs.display());
    host.require_commands(&[&command]);
    let mut input = fx.claim_input();
    let pending = action_ok(&host, "claim_validate", &input);
    assert_eq!(pending["decision"], "passed");
    assert_eq!(pending["publication"], "pending");
    assert_eq!(pending["candidate"], Value::Null);
    assert_eq!(pending["tested_head"], fx.candidate.as_str());
    assert!(locked(&host.claim_logs).is_empty(), "nothing attached");
    input["pull_request"] = json!(PR_NUMBER);
    let mut moved = pending.clone();
    moved["tested_head"] = json!(fx.base_sha);
    input["prevalidated"] = moved;
    let refused = action_err(&host, "claim_validate", &input);
    assert!(refused.to_string().contains("rerun validation"));
    input["prevalidated"] = pending;
    let pinned = action_ok(&host, "claim_validate", &input);
    assert_eq!(pinned["decision"], "passed");
    assert_eq!(pinned["validation"].as_array().unwrap().len(), 1);
    assert_eq!(locked(&host.claim_logs).len(), 1);
    assert_eq!(fs::read_to_string(&runs).unwrap().lines().count(), 1);
    let handoff = json!({
        "workspace_path": fx.repo,
        "base_sync": "local",
        "base_sha": fx.base_sha,
        "pull_request": PR_NUMBER,
        "candidate": pinned["candidate"],
        "validation": pinned["validation"],
    });
    action_ok(&host, "claim_handoff", &handoff);
    assert_eq!(locked(&host.handoffs).len(), 1);
}

/// A launcher environment with only [`MINIMAL_PATH`], plus a substitute login shell whose profile prints a banner and prepends a toolchain directory holding [`PROFILE_TOOL`].
fn login_shell_toolchain(sandbox: &Path) -> (Vec<(String, String)>, PathBuf, PathBuf) {
    let home = sandbox.join("owner-home");
    let tools = home.join(".toolchain/bin");
    fs::create_dir_all(&tools).unwrap();
    let tool = tools.join(PROFILE_TOOL);
    fs::write(&tool, "#!/bin/sh\necho lint-ok\n").unwrap();
    fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).unwrap();
    let shell = home.join("login-shell");
    fs::write(
        &shell,
        format!(
            "#!/bin/sh\n[ \"$1\" = -i ] && shift\n\
             [ \"$1\" = -l ] && [ \"$2\" = -c ] || exit 64\n\
             echo 'Welcome back'\nPATH=\"{}:$PATH\"; export PATH\neval \"$3\"\n",
            tools.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&shell, fs::Permissions::from_mode(0o755)).unwrap();
    let launcher = vec![
        ("HOME".to_string(), home.display().to_string()),
        ("PATH".to_string(), MINIMAL_PATH.to_string()),
    ];
    (launcher, shell, tools)
}

// Conflicting reviewed head at completion [ORB-13890]
fn a_conflicting_reviewed_pr_is_rebased_for_re_review_then_completes(sandbox: &Path) {
    let (fx, host) = fx_host(sandbox);
    open_review(&fx, &host);
    fx.advance_base();
    fx.script_checks(&["dirty"]);
    let error = action_err(&host, "pr_complete", &fx.complete_input());
    assert!(error.to_string().contains("review_gate_stale"), "{error}");
    assert_eq!(fx.head(), fx.candidate, "the checkout is untouched");
    let mut input = fx.complete_input();
    input["re_review_on_conflict"] = json!(true);
    let rebased = action_ok(&host, "pr_complete", &input);
    assert_eq!(rebased["re_review_required"], true);
    assert_eq!(rebased["completed_task_ids"], json!([]));
    assert_eq!(rebased["merge"]["merged"], false);
    let checkpoint = &rebased["rebased"];
    let rebased_head = checkpoint["head_sha"].as_str().unwrap().to_string();
    assert_eq!(rebased_head, fx.head());
    assert_ne!(rebased_head, fx.candidate);
    assert_eq!(checkpoint["rewritten"], true);
    assert_eq!(fx.remote_tip(BRANCH), fx.candidate);
    assert_no_merge_or_landing(&fx, &host, TaskStatus::Review, "rebase");
    // The pipeline reviews the rebased head, then republishes it under the lease the rebase checkpoint carries.
    let pushed = action_ok(
        &host,
        "git_push",
        &json!({ "workspace_path": fx.repo, "job_run_id": RUN_ID, "completed_task_ids": [TASK_ID], "branch": checkpoint["head"], "rewrite_performed": checkpoint["rewritten"], "rewrite_head_before": checkpoint["head_sha_before"], "expected_remote_sha": checkpoint["remote_sha_before"], }),
    );
    assert_eq!(pushed["local_sha"], rebased_head.as_str());
    assert_eq!(fx.remote_tip(BRANCH), rebased_head);
    fx.script_checks(&["success"]);
    let mut reviewed = fx.complete_input();
    reviewed["published_head_sha"] = json!(rebased_head);
    reviewed["reviewed_head_sha"] = json!(rebased_head);
    let completed = action_ok(&host, "pr_complete", &reviewed);
    assert_eq!(completed["re_review_required"], false);
    assert_eq!(completed["merge"]["merged"], true);
    assert_eq!(fx.merge_requests(), squash(&rebased_head));
    assert_eq!(host.landings().len(), 1);
    assert_eq!(host.landings()[0].reviewed_head_sha, rebased_head);
    assert_eq!(host.status(TASK_ID), TaskStatus::Done);
}

/// ORB-14344's shape: completion's rebase conflicts on base B, recovery certifies the candidate on B, and the base advances to B' before the retry, which re-pins to B'.
fn a_recovered_completion_rebase_follows_a_clean_base_advance_and_lands(sandbox: &Path) {
    let (fx, host) = fx_host(sandbox);
    open_for_completion(&fx, &host);
    fx.commit_on_base(FEATURE, "base change\n");
    let base = fx.local_tip(BASE);
    fx.script_checks(&["dirty", "dirty", "success"]);
    let input = completion_with_step(&fx);
    let conflict = completion_conflict(action(&host, "pr_complete", &input));
    assert_eq!(conflict.target_base_sha, base);
    let recovered = recover_completion(&fx, &host, &conflict, "resolved\n");
    fx.commit_on_base("other.txt", "advanced\n");
    let advanced = fx.local_tip(BASE);
    let forged = json!({
        "workspace_path": fx.repo,
        "job_run_id": RUN_ID,
        "completed_task_ids": [TASK_ID],
        "step_id": COMPLETE_STEP,
        "head": BRANCH,
        "head_sha": fx.candidate,
        "base": BASE,
        "base_ref": BASE,
        "base_sha": advanced,
        "remote_sha": "0".repeat(40),
        "commits_behind": 2,
        "sync_required": true,
    });
    let error = action_err(&host, "git_rebase", &forged);
    assert!(error.to_string().contains("provenance does not match"));
    assert_eq!(fx.head(), recovered, "the refusal touches nothing");
    let completed = action_ok(&host, "pr_complete", &input);
    let landed = fx.head();
    assert_ne!(landed, recovered);
    assert!(is_ancestor(&fx.repo, &advanced, &landed));
    assert_eq!(
        fs::read_to_string(fx.repo.join(FEATURE)).unwrap(),
        "resolved\n"
    );
    assert_eq!(completed["merge"]["merged"], true);
    assert_landed_exactly(&fx, &host, &landed, "landed");
    let certificates = host.recovery_certificates();
    let [_, (_, step, chased)] = certificates.as_slice() else {
        panic!("expected the recovery and its chase, got {certificates:#?}");
    };
    assert_eq!(step, COMPLETE_STEP);
    assert_eq!(chased["head_sha"], landed);
    assert_eq!(chased["head_sha_before"], fx.candidate);
    assert_eq!(chased["target_base_sha"], advanced);
    assert_eq!(chased["base_sha"], advanced);
    assert_eq!(chased["chased_from"], recovered);
    assert_eq!(chased["recovery_attempt"], 2);
}

fn conflicting_base_advances_after_recovery_are_chased_until_the_bound(sandbox: &Path) {
    let (fx, host) = fx_host(sandbox);
    open_for_completion(&fx, &host);
    fx.commit_on_base(FEATURE, "base change 0\n");
    fx.script_checks(&["dirty"]);
    let input = completion_with_step(&fx);
    let conflict = completion_conflict(action(&host, "pr_complete", &input));
    let mut recovered = recover_completion(&fx, &host, &conflict, "resolved 0\n");
    let mut chased = 0;
    let exhausted = loop {
        assert!(chased <= 5, "the chase must be bounded");
        fx.commit_on_base(FEATURE, &format!("base change {}\n", chased + 1));
        let advanced = fx.local_tip(BASE);
        let conflict = match action(&host, "pr_complete", &input) {
            Err(OrbitError::RecoverableVcsConflict(conflict)) => conflict,
            Err(error) => break error,
            Ok(output) => panic!("a conflicting chase cannot merge: {output:#}"),
        };
        assert_eq!(conflict.target_base_sha, advanced);
        assert_eq!(rebase_state(&fx.repo, "orig-head"), fx.candidate);
        assert!(conflict.diagnostic.contains(&recovered), "{conflict:?}");
        chased += 1;
        recovered = recover_completion(&fx, &host, &conflict, &format!("resolved {chased}\n"));
    };
    assert!(
        matches!(&exhausted, OrbitError::DeliveryRefused { refusal, .. }
            if refusal.error_code() == "base_chase_exhausted"),
        "exhaustion must hold completion for the drain, not fail and strand review: {exhausted}"
    );
    assert_eq!(
        chased, 2,
        "ORB-21441: one attempt keeps the two-chase bound"
    );
    assert_eq!(fx.head(), recovered, "the last certified recovery is kept");
    assert_eq!(fx.git(&["status", "--porcelain"]), "");
    assert_no_merge_or_landing(&fx, &host, TaskStatus::Review, "chase");

    // The owner drain resumes the stopped completion with its certified
    // checkpoint, while the new run owns a fresh, bounded attempt ledger.
    let retry = "jrun-chase-retry";
    let mut resumed = completion_retry_input(&host, &input, RUN_ID, retry);
    for chase in 1..=2 {
        let conflict = completion_conflict(action(&host, "pr_complete", &resumed));
        recover_completion_in_run(&fx, &host, &conflict, &format!("retry {chase}\n"), retry);
        fx.commit_on_base(FEATURE, &format!("base during retry {chase}\n"));
    }
    let exhausted_retry = action_err(&host, "pr_complete", &resumed);
    assert!(
        matches!(exhausted_retry, OrbitError::DeliveryRefused { refusal, .. }
        if refusal.error_code() == "base_chase_exhausted"),
        "ORB-21441: a resumed attempt also stops after two chases"
    );
    assert_eq!(
        host.rebase_recovery_attempts(retry, COMPLETE_STEP)
            .unwrap()
            .len(),
        2
    );
    let final_retry = "jrun-chase-stable";
    resumed = completion_retry_input(&host, &input, retry, final_retry);
    let conflict = completion_conflict(action(&host, "pr_complete", &resumed));
    recover_completion_in_run(&fx, &host, &conflict, "resolved after yield\n", final_retry);
    fx.script_checks(&["dirty", "success"]);
    let completed = action_ok(&host, "pr_complete", &resumed);
    assert_eq!(completed["merge"]["merged"], true);
    assert_eq!(host.status(TASK_ID), TaskStatus::Done);
    assert_eq!(
        host.rebase_recovery_attempts(RUN_ID, COMPLETE_STEP)
            .unwrap()
            .len(),
        chased + 1
    );
    assert_eq!(
        host.rebase_recovery_attempts(final_retry, COMPLETE_STEP)
            .unwrap()
            .len(),
        1
    );
}

/// Copy the certified source checkpoint and authenticate the same-job retry
/// ancestry, as the owner's checkpoint resume does.
fn completion_retry_input(host: &DeliveryHost, input: &Value, source: &str, retry: &str) -> Value {
    for (run, parent, state) in [(source, None, "held"), (retry, Some(source), "running")] {
        locked(&host.runs).entry(run.into()).or_insert_with(|| {
            serde_json::from_value(json!({
                "run_id": run, "job_id": "task_pr_pipeline", "attempt": 1,
                "state": state, "scheduled_at": Utc::now(), "created_at": Utc::now(),
                "retry_source_run_id": parent,
            }))
            .unwrap()
        });
    }
    let mut state = host.read_run_state(source).unwrap().unwrap();
    state.run_id = retry.into();
    locked(&host.run_states).insert(retry.into(), state);
    let mut resumed = input.clone();
    resumed["run_id"] = json!(retry);
    resumed
}

/// [`Fixture::complete_ungated_input`] as the dispatcher hands it to the completion step.
fn completion_with_step(fx: &Fixture) -> Value {
    let mut input = fx.complete_ungated_input();
    input["step_id"] = json!(COMPLETE_STEP);
    input
}

fn completion_conflict(outcome: Res<Value>) -> RecoverableVcsConflict {
    match outcome {
        Err(OrbitError::RecoverableVcsConflict(conflict)) => *conflict,
        other => panic!("expected a recoverable completion conflict, got {other:?}"),
    }
}

/// Resolve completion's stopped rebase with `resolution` and certify it the way conflict recovery's host continuation does, returning the recovered HEAD.
fn recover_completion(
    fx: &Fixture,
    host: &DeliveryHost,
    conflict: &RecoverableVcsConflict,
    resolution: &str,
) -> String {
    recover_completion_in_run(fx, host, conflict, resolution, RUN_ID)
}

fn recover_completion_in_run(
    fx: &Fixture,
    host: &DeliveryHost,
    conflict: &RecoverableVcsConflict,
    resolution: &str,
    run_id: &str,
) -> String {
    fs::write(fx.repo.join(FEATURE), resolution).unwrap();
    fx.git(&["add", FEATURE]);
    fx.git(&["-c", "core.editor=true", "rebase", "--continue"]);
    let head = fx.head();
    let attempt = host
        .begin_rebase_recovery_attempt(
            run_id,
            COMPLETE_STEP,
            &RebaseRecoveryAttemptScope {
                workspace_path: path_str(&fx.repo).to_string(),
                head_sha_before: fx.candidate.clone(),
                target_base_sha: conflict.target_base_sha.clone(),
            },
        )
        .unwrap();
    host.checkpoint_rebase_recovery(
        run_id,
        COMPLETE_STEP,
        &json!({
            "run_id": run_id,
            "step_id": COMPLETE_STEP,
            "task_ids": [TASK_ID],
            "workspace_path": fx.repo,
            "head": BRANCH,
            "head_sha_before": fx.candidate,
            "original_base_sha": conflict.original_base_sha,
            "base_ref": format!("refs/heads/{BASE}"),
            "target_base_sha": conflict.target_base_sha,
            "base_sha": conflict.target_base_sha,
            "remote_sha_before": fx.candidate,
            "head_sha": head,
            "companion_paths": [],
            "rewritten": true,
            "recovery_attempt": attempt,
        }),
    )
    .unwrap();
    head
}

/// A file of the checkout's stopped rebase.
fn rebase_state(checkout: &Path, name: &str) -> String {
    let path = git(
        checkout,
        &["rev-parse", "--git-path", &format!("rebase-merge/{name}")],
    );
    fs::read_to_string(checkout.join(path))
        .unwrap()
        .trim()
        .to_string()
}

fn is_ancestor(repo: &Path, ancestor: &str, descendant: &str) -> bool {
    crate::git_test_support::command()
        .args(["merge-base", "--is-ancestor", ancestor, descendant])
        .current_dir(repo)
        .status()
        .unwrap()
        .success()
}

fn required_validation_without_commands_is_a_no_op(sandbox: &Path) {
    let (fx, host) = fx_host(sandbox);
    fx.write_repo("untracked.txt", "left behind\n");
    let validated = validate_ok(&fx, &host);
    assert_eq!(validated["decision"], "skipped_no_required_commands");
    assert_eq!(validated["commands"], json!([]));
    assert_eq!(validated["validation"], json!([]));
    // The skip still names the candidate it observed, for a later reader to
    // bind; nothing claims a command ran on it.
    assert_eq!(validated["tested_head"], fx.candidate.as_str());
    assert_eq!(validated["branch"], BRANCH);
    assert_eq!(validated["base_sha"], fx.base_sha.as_str());
    assert!(validated.get("tested_tree").is_none(), "{validated}");
    assert!(locked(&host.artifacts).is_empty());
}

fn claimed_validation_without_commands_is_a_recorded_no_op(sandbox: &Path) {
    let (fx, host) = fx_host(sandbox);
    let input = fx.claim_input();
    let validated = action_ok(&host, "claim_validate", &input);
    assert_eq!(validated["decision"], "skipped_no_required_commands");
    assert!(validated["note"].is_string(), "{validated}");
    assert_eq!(validated["commands"], json!([]));
    assert_eq!(validated["validation"], json!([]));
    assert_eq!(validated["tested_head"], fx.candidate.as_str());
    assert!(locked(&host.claim_logs).is_empty());
    let mut handoff_input = input.clone();
    handoff_input["candidate"] = validated["candidate"].clone();
    handoff_input["validation"] = validated["validation"].clone();
    let handed = action_ok(&host, "claim_handoff", &handoff_input);
    assert_eq!(handed["handed_off"], true);
    assert_eq!(handed["merged"], false);
    let handoffs = locked(&host.handoffs);
    assert_eq!(handoffs.len(), 1);
    assert!(handoffs[0].validation.is_empty());
    assert_eq!(handoffs[0].candidate.candidate.commit, fx.candidate);
    assert_eq!(
        handoffs[0].candidate.delivery,
        HandoffDelivery::LocalCandidate
    );
    assert!(
        !handoffs[0].execution_summary.contains("validation passed"),
        "a handoff that ran no check must not report one passing: {}",
        handoffs[0].execution_summary
    );
}

/// A leaf that ran the before-PR gate hands its review off as typed evidence for the exact candidate, and a leaf without it reports `not_required` rather than inventing a review [ORB-13895].
fn claimed_handoff_carries_before_pr_evidence_only_for_its_candidate(sandbox: &Path) {
    let (fx, host) = fx_host(sandbox);
    let mut input = fx.claim_input();
    let validated = action_ok(&host, "claim_validate", &input);
    input["candidate"] = validated["candidate"].clone();
    input["validation"] = validated["validation"].clone();
    let evidence = |head: &str| {
        json!({
            "attempt_id": "attempt-1",
            "verdict": "accept_with_fixes",
            "reviewed_head_sha": head,
            "reviewed_base_sha": fx.base_sha,
            "reviewer_commit": head,
            "reviewer_crew": "reviewer",
            "reviewer_run_id": "leaf-run",
            "certificate": {"path": "review-gate.json", "sha256": "0".repeat(64)},
        })
    };
    let mut moved = input.clone();
    moved["review_evidence"] = evidence(&fx.base_sha);
    let refused = action_err(&host, "claim_handoff", &moved);
    assert!(matches!(refused, OrbitError::PolicyDenied(_)), "{refused}");
    assert!(host.handoffs().is_empty());
    let mut reviewed = input.clone();
    reviewed["review_evidence"] = evidence(&fx.candidate);
    action_ok(&host, "claim_handoff", &reviewed);
    action_ok(&host, "claim_handoff", &input);
    let handoffs = locked(&host.handoffs);
    assert_eq!(handoffs[0].review.policy, ReviewTiming::BeforePr);
    let carried = handoffs[0].review.evidence().unwrap();
    assert_eq!(carried.reviewed_head_sha, fx.candidate);
    assert_eq!(carried.verdict, ReviewVerdict::AcceptWithFixes);
    assert_eq!(handoffs[1].review.policy, ReviewTiming::None);
    assert_eq!(
        handoffs[1].review.disposition,
        HandoffReviewDisposition::NotRequired
    );
}

fn claimed_handoff_without_logs_is_refused_when_commands_are_required(sandbox: &Path) {
    let (fx, host) = fx_host_requiring(sandbox, &["true"]);
    let mut input = fx.claim_input();
    let validated = action_ok(&host, "claim_validate", &input);
    assert_eq!(validated["decision"], "passed");
    assert_eq!(locked(&host.claim_logs).len(), 1);
    input["candidate"] = validated["candidate"].clone();
    input["validation"] = json!([]);
    let refused = action_err(&host, "claim_handoff", &input);
    assert!(matches!(refused, OrbitError::PolicyDenied(_)), "{refused}");
    assert!(host.handoffs().is_empty());
}

/// A recorded admitted review gate's output for attempt `attempt_id` in lineage `lineage`, reviewed by `codex / review-model`.
fn admitted_review(attempt_id: &str, lineage: &str) -> Value {
    serde_json::to_value(ReviewGateAdmissionOutput::Admitted(Box::new(
        ReviewGateAdmitted {
            decision: ReviewGateDecision::Admitted,
            held_attempt_id: None,
            first_task_id: TASK_ID.into(),
            attempt_id: attempt_id.into(),
            attempt_index: 1,
            lineage_key: lineage.into(),
            timing: ReviewTiming::BeforePr,
            timing_source: "workspace".into(),
            reviewer: ReviewGateReviewer {
                crew: "reviewers".into(),
                crew_source: "workspace".into(),
                provider: "codex".into(),
                model: "review-model".into(),
                reasoning_effort: None,
                eligible_pool: Vec::new(),
                auto_effort: None,
            },
            owed_evidence: Vec::new(),
            owner_owed_evidence: Vec::new(),
            host_validation: Vec::new(),
            base_sha: "0".repeat(40),
            base_tree: "0".repeat(40),
            head_sha: "0".repeat(40),
            head_tree: "0".repeat(40),
            implementation_commit_count: 1,
            task_meaning_digest: "digest".into(),
            task_selectors: BTreeMap::new(),
            evidence_carry: Value::Null,
            manifest_artifact: REVIEW_MANIFEST_ARTIFACT.into(),
            report_artifact: REVIEW_REPORT_ARTIFACT.into(),
            budget: ReviewBudget::default(),
            remaining: ReviewConsumption { seconds: 1800 },
            started_at: Utc::now(),
            selective_receipt: None,
        },
    )))
    .unwrap()
}

fn a_failure_handoff_releases_the_run_s_review_attempts_even_for_a_bundle(sandbox: &Path) {
    let fx = Fixture::new(sandbox);
    let host = DeliveryHost::new(&fx.repo, TaskStatus::Review);
    host.publish_pr(TASK_ID);
    let admission =
        |attempt: &str| admitted_review(attempt, "ws/T-LANDING/agent-main/jrun-landing");
    let handoff = action_ok(
        &host,
        "pr_failure_handoff",
        &json!({ "failed_step_id": "re_review", "error_code": "pipeline_step_failed", "error_message": "reviewer exceeded its wall clock", "run_id": RUN_ID, "job_input": {"task_ids": [TASK_ID]}, "pipeline": { "worktree": {"job_run_id": RUN_ID, "workspace_path": fx.repo}, "review_gate_admit": admission("rvw-first-1"), "re_review_gate_admit": admission("rvw-first-2"), }, }),
    );
    let released = host
        .releases()
        .into_iter()
        .map(|request| (request.run_id, request.attempt_id))
        .collect::<Vec<_>>();
    assert_eq!(
        released,
        vec![
            (RUN_ID.to_string(), "rvw-first-1".to_string()),
            (RUN_ID.to_string(), "rvw-first-2".to_string()),
        ]
    );
    assert_eq!(host.status(TASK_ID), TaskStatus::Review, "{handoff}");
    assert_eq!(fx.forge_state("pr-head"), None);
    action_err(
        &host,
        "pr_failure_handoff",
        &json!({ "failed_step_id": "review_gate", "error_code": "pipeline_step_failed", "error_message": "reviewer exceeded its wall clock", "run_id": "jrun-bundle", "job_input": {"task_ids": [TASK_ID, "T-BUNDLED"]}, "pipeline": {"review_gate_admit": admission("rvw-bundle-1")}, }),
    );
    assert_eq!(
        host.releases()
            .last()
            .map(|request| request.attempt_id.as_str()),
        Some("rvw-bundle-1"),
        "the bundle's failed reviewer step still closed its attempt"
    );
}

/// The shipped `task_pr_pipeline` failure hook, run after its `worktree` step fails: the engine dispatches the hook with the run's checkpoints so far, which hold no `worktree` entry.
fn run_shipped_worktree_failure(host: &DeliveryHost) -> Result<(), String> {
    let shipped = shipped_job("task_pr_pipeline.yaml");
    let mut job = job_asset(json!([{
        "id": "worktree",
        "spec": { "type": "deterministic", "action": "test_stub_worktree", "config": {} },
    }]));
    job.failure_activity = shipped.failure_activity.clone();
    let catalog = activity_catalog(&["pr_failure_handoff"]);
    resolve_job_catalog_refs_for_execution(&mut job, &catalog).unwrap();
    run_job(host, &job)
}

/// [ORB-17710] A `worktree` step that fails before its checkpoint leaves the run without a checkout.
fn a_worktree_step_failure_ends_the_failure_hook_as_no_candidate(sandbox: &Path) {
    let (fx, host) = fx_host(sandbox);
    let remote_before = fx.remote_tip(BRANCH);
    host.fail("test_stub_worktree", WORKTREE_FAILURE);
    let error = run_shipped_worktree_failure(&host).unwrap_err();
    assert!(error.contains(WORKTREE_FAILURE));
    assert!(!error.contains("missing pipeline.worktree checkpoint"));
    let checkpoints = host.failure_checkpoints();
    let [(activity, failed_step, output)] = checkpoints.as_slice() else {
        panic!("the hook completes once and is checkpointed: {checkpoints:?}");
    };
    assert_eq!(activity, "pr_failure_handoff");
    assert_eq!(failed_step, "worktree");
    assert_eq!(output["decision"], "no_candidate", "{output}");
    assert_eq!(fx.forge_state("pr-head"), None, "no PR is opened");
    assert_eq!(fx.remote_tip(BRANCH), remote_before, "nothing was pushed");
    assert_eq!(host.status(TASK_ID), TaskStatus::InProgress);
}

/// [ORB-17710] The no-op closes the run's admitted review attempts first and touches nothing else.
fn a_failure_before_the_worktree_checkpoint_releases_reviews_and_a_later_gap_is_refused(
    sandbox: &Path,
) {
    let (fx, host) = fx_host(sandbox);
    let admission = admitted_review("rvw-worktree-1", "ws/T-LANDING/agent-main/jrun-landing");
    let handoff = action_ok(
        &host,
        "pr_failure_handoff",
        &json!({ "failed_step_id": "worktree", "error_code": "pipeline_step_failed", "error_message": WORKTREE_FAILURE, "run_id": RUN_ID, "job_input": {"task_ids": [TASK_ID]}, "pipeline": {"review_gate_admit": admission}, }),
    );
    assert_eq!(handoff["decision"], "no_candidate", "{handoff}");
    let released = host
        .releases()
        .into_iter()
        .map(|request| request.attempt_id)
        .collect::<Vec<_>>();
    assert_eq!(released, vec!["rvw-worktree-1".to_string()]);
    assert_eq!(fx.forge_state("pr-head"), None, "no PR is opened");
    assert_eq!(host.status(TASK_ID), TaskStatus::InProgress);
    let error = action_err(
        &host,
        "pr_failure_handoff",
        &json!({ "failed_step_id": "implement_bundle", "error_code": "pipeline_step_failed", "error_message": "implementer exited", "run_id": RUN_ID, "job_input": {"task_ids": [TASK_ID]}, "pipeline": {}, }),
    );
    assert!(
        error
            .to_string()
            .contains("missing pipeline.worktree checkpoint")
    );
}

/// Owner revalidation records only uncovered reviewer paths, with review provenance.
#[test]
fn review_revalidation_widening() {
    isolated("review_revalidation_widening", |sandbox| {
        for (name, selectors, files, uncovered, revalidate) in rows_by_name! {
            "review_revalidation_widens_selectors_for_a_reviewer_change_outside_task_ownership" => (
                &["file:src/feature.txt"][..],
                &[("docs/fix.md", "reviewer fix\n")][..],
                &["docs/fix.md"][..],
                true
            );
            "review_revalidation_preserves_quoted_reviewer_filenames" => (
                &["file:src/feature.txt", "file:docs/café.md"][..],
                &[
                    ("docs/café.md", "already covered\n"),
                    ("docs/new\nline.md", "newline name\n"),
                    ("docs/quote\".md", "quote name\n"),
                    ("docs/trailing.md ", "trailing space\n"),
                ][..],
                &["docs/new\nline.md", "docs/quote\".md", "docs/trailing.md "][..],
                false
            )
        } {
            run_named_row(sandbox, name, |row| {
                let (fx, host) = fx_host(row);
                host.set_context_files(TASK_ID, selectors);
                for (path, contents) in files {
                    fx.commit(path, contents);
                }
                let fixed_head = fx.head();
                let mut input = fx.validate_input();
                input["ownership_base_sha"] = json!(fx.candidate);
                let validated = action_ok(&host, "candidate_validate", &input);

                let owned: Vec<_> = files.iter().map(|(path, _)| *path).collect();
                assert_eq!(validated["owned_paths"], json!(owned), "{name}");
                assert_eq!(
                    fx.head(),
                    fixed_head,
                    "{name}: validation changes no commit"
                );
                assert_eq!(
                    host.widenings(),
                    vec![(
                        TASK_ID.to_string(),
                        ContextWideningStep::Review,
                        "candidate_validate".to_string(),
                        uncovered
                            .iter()
                            .map(ToString::to_string)
                            .collect::<Vec<_>>(),
                    )],
                    "{name}: only uncovered literal paths widen"
                );

                if revalidate {
                    action_ok(&host, "candidate_validate", &input);
                    assert_eq!(
                        host.widenings().len(),
                        1,
                        "{name}: owned paths widen nothing"
                    );
                }
            });
        }
    });
}

/// [ORB-13989] A reviewer commit that fails owner revalidation rejects the candidate.
fn a_failed_review_revalidation_rejects_and_preserves_both_commits(sandbox: &Path) {
    let (fx, host) = fx_host(sandbox);
    let fixed_head = fx.commit("src/feature.txt", "reviewer fix\n");
    let handoff = action_ok(
        &host,
        "pr_failure_handoff",
        &json!({ "failed_step_id": "review_validate", "error_code": "pipeline_step_failed", "error_message": "required validation 'make test' did not pass", "run_id": RUN_ID, "job_input": {"task_ids": [TASK_ID], "base_branch": BASE, "base_sync": "local"}, "pipeline": { "worktree": {"job_run_id": RUN_ID, "workspace_path": fx.repo}, "sync_base": {"head": BRANCH, "base": BASE, "base_ref": BASE}, "review_gate_admit": admitted_review( "rvw-fixes-1", "ws/T-LANDING/agent-main/jrun-landing", ), "review_gate_settle": { "gate": "passed", "verdict": "accept_with_fixes", "reviewed_head_sha": fixed_head, "implementation_head_sha": fx.candidate, "reviewer_fixed": true, }, }, }),
    );
    assert_eq!(handoff["decision"], "blocked_review_gate", "{handoff}");
    assert_eq!(handoff["partial_repair_commit"], Value::Null, "{handoff}");
    assert_eq!(fx.head(), fixed_head, "nothing is amended or added");
    assert_eq!(fx.git(&["rev-parse", "HEAD^"]), fx.candidate);
    assert_eq!(fx.remote_tip(BRANCH), fixed_head, "both commits are pushed");
    assert_eq!(fx.forge_state("pr-head"), None, "no PR is opened");
    assert_eq!(host.status(TASK_ID), TaskStatus::Blocked);
    let history = host.history(TASK_ID);
    let failures: Vec<_> = history
        .iter()
        .filter_map(|entry| {
            orbit_types::workflow::RecordedReviewFixValidationFailure::from_entry(entry)
                .map(|failure| (entry, failure))
        })
        .collect();
    assert_eq!(failures.len(), 1);
    let (entry, failure) = &failures[0];
    assert_eq!(failure.schema_version, 1);
    assert_eq!(failure.run_id, RUN_ID);
    assert_eq!(failure.attempt_id.as_deref(), Some("rvw-fixes-1"));
    assert_eq!(failure.candidate_commit, fixed_head);
    assert!(entry.decision.is_none(), "no new task decision shape");
    let comments = host.comments(TASK_ID);
    let comment = comments.last().unwrap();
    assert_failure_comment(&comment.message);
    assert_eq!((entry.at, &entry.by), (comment.at, &comment.by));
    assert_eq!(
        orbit_types::workflow::review_fix_validation_failure_times(&history, &comments),
        vec![comment.at],
        "the typed event and its escalation comment count once"
    );
    let legacy = TaskComment {
        actor: None,
        at: comment.at,
        by: "system".to_string(),
        message: concat!(
            "## Review gate escalation\n\n",
            "Verdict: `reject`. The reviewer's fixes did not pass owner revalidation."
        )
        .to_string(),
        operation_id: None,
    };
    assert_eq!(
        orbit_types::workflow::review_fix_validation_failure_times(&[], &[legacy]),
        Vec::<chrono::DateTime<chrono::Utc>>::new(),
        "comment-only escalation prose no longer counts without the typed history event"
    );
    assert_eq!(
        host.releases()
            .into_iter()
            .map(|request| request.attempt_id)
            .collect::<Vec<_>>(),
        vec!["rvw-fixes-1".to_string()],
        "the admitted attempt is closed"
    );
}

fn a_reviewer_timeout_preserves_its_candidate_and_requeues_without_blocking(sandbox: &Path) {
    let (fx, host) = fx_host(sandbox);
    let handoff = action_ok(
        &host,
        "pr_failure_handoff",
        &json!({ "failed_step_id": "review", "error_code": ReviewGateRefusal::TimeoutIncomplete.error_code(), "error_message": "review_timeout_incomplete: reviewer exceeded its wall clock", "run_id": RUN_ID, "job_input": {"task_ids": [TASK_ID], "base_branch": BASE, "base_sync": "local"}, "pipeline": { "worktree": {"job_run_id": RUN_ID, "workspace_path": fx.repo}, "sync_base": {"head": BRANCH, "base": BASE, "base_ref": BASE}, "review_gate_admit": admitted_review("rvw-partial", "lineage"), }, }),
    );
    assert_eq!(handoff["decision"], "incomplete_review_timeout");
    assert_eq!(host.status(TASK_ID), TaskStatus::Backlog);
    assert_eq!(fx.remote_tip(BRANCH), fx.candidate);
    assert_eq!(fx.forge_state("pr-head"), None);
}

/// Seed the persisted evidence hold; provenance stays optional so the forged
/// agent-written artifact is still exercised independently of a system hold.
fn seed_evidence_hold(fx: &Fixture, host: &DeliveryHost, attempt: &str, system: bool) -> Value {
    let hold = json!({
        "schema_version": 1, "attempt_id": attempt, "lineage_key": "lineage", "run_id": RUN_ID,
        "candidate": {"commit": fx.candidate, "tree": fx.git(&["rev-parse", "HEAD^{tree}"])},
        "task_meaning_digest": "meaning",
        "requirements": [{"kind": "native_os", "name": "macOS native", "command": "native run", "artifact": "macos.json"}],
    });
    locked(&host.artifacts).insert(
        (TASK_ID.into(), "review-evidence-hold.json".into()),
        serde_json::to_vec(&hold).unwrap(),
    );
    if system {
        locked(&host.artifact_creators).insert(
            (TASK_ID.into(), "review-evidence-hold.json".into()),
            "system".into(),
        );
    }
    hold
}

fn an_external_evidence_handoff_holds_while_a_substantive_rejection_blocks(sandbox: &Path) {
    let (fx, host) = fx_host(sandbox);
    seed_evidence_hold(&fx, &host, "rvw-held", true);
    // Settlement never reaches the handoff with a hold: it ends the run held. The hold reaches the handoff only as an admission refusal.
    let mut input = json!({
        "failed_step_id": "review_gate_admit", "error_code": ReviewGateRefusal::AwaitingEvidence.error_code(),
        "error_message": "review_awaiting_evidence: native macOS run", "run_id": RUN_ID,
        "job_input": {"task_ids": [TASK_ID], "base_branch": BASE, "base_sync": "local"},
        "pipeline": {"worktree": {"job_run_id": RUN_ID, "workspace_path": fx.repo},
            "sync_base": {"head": BRANCH, "base": BASE, "base_ref": BASE}},
    });
    let held = action_ok(&host, "pr_failure_handoff", &input);
    assert_eq!(held["decision"], "awaiting_review_evidence");
    assert_eq!(host.status(TASK_ID), TaskStatus::InProgress);
    assert_eq!(fx.forge_state("pr-head"), None);
    input["failed_step_id"] = json!("review_gate_settle");
    input["error_code"] = json!(ReviewGateRefusal::Blocked.error_code());
    input["error_message"] = json!("review_gate_blocked: changes_required; wrong approach");
    let rejected = action_ok(&host, "pr_failure_handoff", &input);
    assert_eq!(rejected["decision"], "blocked_review_gate");
    assert_eq!(host.status(TASK_ID), TaskStatus::Blocked);
    let forged_fx = Fixture::new(sandbox);
    let forged_host = DeliveryHost::new(&forged_fx.repo, TaskStatus::InProgress);
    seed_evidence_hold(&forged_fx, &forged_host, "rvw-forged", false);
    let forged = action_ok(
        &forged_host,
        "pr_failure_handoff",
        &json!({ "failed_step_id": "review_gate_admit", "error_code": ReviewGateRefusal::AwaitingEvidence.error_code(), "error_message": "review_awaiting_evidence: native macOS run", "run_id": RUN_ID, "job_input": {"task_ids": [TASK_ID], "base_branch": BASE, "base_sync": "local"}, "pipeline": {"worktree": {"job_run_id": RUN_ID, "workspace_path": forged_fx.repo}, "sync_base": {"head": BRANCH, "base": BASE, "base_ref": BASE}}, }),
    );
    assert_eq!(forged["decision"], "blocked_review_gate");
    assert_eq!(forged_host.status(TASK_ID), TaskStatus::Blocked);
}

/// ORB-14651: a requeued evidence-held task is admitted again by a later run.
fn an_admission_refusal_for_held_evidence_stays_held_not_escalated(sandbox: &Path) {
    const RERUN_ID: &str = "jrun-landing-rerun";
    let (fx, host) = fx_host(sandbox);
    // The operator requeue leaves the task in backlog; the rerun's admission moves it back to in-progress and claims it for the rerun before the handoff.
    locked(&host.tasks).get_mut(TASK_ID).unwrap().job_run_id = Some(RERUN_ID.to_string());
    let hold = seed_evidence_hold(&fx, &host, "rvw-held", true);
    // Admission refused before reserving an attempt, so no `review_gate_admit` output reaches the handoff.
    let mut input = json!({
        "failed_step_id": "review_gate_admit", "error_code": ReviewGateRefusal::AwaitingEvidence.error_code(),
        "error_message": "review_awaiting_evidence: named external checks have not arrived for the held candidate",
        "run_id": RERUN_ID,
        "job_input": {"task_ids": [TASK_ID], "base_branch": BASE, "base_sync": "local"},
        "pipeline": {"worktree": {"job_run_id": RERUN_ID, "workspace_path": fx.repo},
            "sync_base": {"head": BRANCH, "base": BASE, "base_ref": BASE}},
    });
    let held = action_ok(&host, "pr_failure_handoff", &input);
    assert_eq!(held["decision"], "awaiting_review_evidence");
    assert_eq!(host.status(TASK_ID), TaskStatus::InProgress);
    assert_eq!(fx.forge_state("pr-head"), None);
    let mut other_candidate = hold.clone();
    other_candidate["candidate"]["commit"] = json!("0000000000000000000000000000000000000000");
    locked(&host.artifacts).insert(
        (TASK_ID.into(), "review-evidence-hold.json".into()),
        serde_json::to_vec(&other_candidate).unwrap(),
    );
    let stale = action_ok(&host, "pr_failure_handoff", &input);
    assert_eq!(stale["decision"], "blocked_review_gate");
    assert_eq!(host.status(TASK_ID), TaskStatus::Blocked);
    locked(&host.artifacts).insert(
        (TASK_ID.into(), "review-evidence-hold.json".into()),
        serde_json::to_vec(&hold).unwrap(),
    );
    host.set_status(TASK_ID, TaskStatus::InProgress);
    input["error_code"] = json!("pipeline_step_failed");
    let untyped = action_ok(&host, "pr_failure_handoff", &input);
    assert_eq!(untyped["decision"], "blocked_review_gate", "ORB-15714");
    assert_eq!(host.status(TASK_ID), TaskStatus::Blocked);
    host.set_status(TASK_ID, TaskStatus::InProgress);
    input["error_message"] = json!("review_gate_stale: completion rebased a reviewed head");
    let substantive = action_ok(&host, "pr_failure_handoff", &input);
    assert_eq!(substantive["decision"], "blocked_review_gate");
    assert_eq!(host.status(TASK_ID), TaskStatus::Blocked);
}

// Fixtures
fn fixture_push_refuses_non_file_transports_without_network(sandbox: &Path) {
    let (fx, host) = fx_host(sandbox);
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("https://{}/remote.git", listener.local_addr().unwrap());
    fx.git(&["remote", "set-url", "origin", &url]);
    let refused = std::panic::catch_unwind(|| fx.git(&["push", "origin", BRANCH]));
    let refusal = refused.unwrap_err().downcast::<String>().unwrap();
    assert!(refusal.starts_with("refusing fixture push to non-local origin"));
    for clear_policy_variable in [false, true] {
        let mut command = crate::git_test_support::command();
        command
            .args(["push", "origin", BRANCH])
            .current_dir(&fx.repo);
        if clear_policy_variable {
            command.env_remove("GIT_ALLOW_PROTOCOL");
        }
        let output = command.output().unwrap();
        assert!(!output.status.success());
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("transport 'https' not allowed"),
            "Git must refuse before resolving or connecting: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let error = execute_deterministic_action(
        &host,
        "git_push",
        &json!({}),
        &fx.push_input(),
        false,
        &HashMap::new(),
        None,
    )
    .unwrap_err();
    assert!(error.to_string().contains("transport 'https' not allowed"));
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

fn fixture_push_guard_checks_all_effective_push_urls(sandbox: &Path) {
    let fx = Fixture::new(sandbox);
    let remote = fx.forge.join("remote.git");
    for case in ["second_pushurl", "rewrite"] {
        if case == "second_pushurl" {
            fx.git(&[
                "config",
                "--add",
                "remote.origin.pushurl",
                path_str(&remote),
            ]);
            fx.git(&[
                "config",
                "--add",
                "remote.origin.pushurl",
                "https://fixture.invalid/remote.git",
            ]);
        } else {
            fx.git(&["config", "--unset-all", "remote.origin.pushurl"]);
            fx.git(&[
                "config",
                "url.https://fixture.invalid/.pushInsteadOf",
                path_str(&remote),
            ]);
        }
        let refused = std::panic::catch_unwind(|| fx.git(&["push", "origin", BRANCH]));
        let refusal = refused.unwrap_err().downcast::<String>().unwrap();
        assert!(
            refusal.starts_with("refusing fixture push to non-local origin"),
            "{case} must refuse before starting git push: {refusal}"
        );
        assert_eq!(fx.remote_tip(BRANCH), fx.candidate);
    }
}

/// The tip of `branch` in the bare repository at `bare`, when it has one.
fn bare_tip(bare: &Path, branch: &str) -> Option<String> {
    let output = crate::git_test_support::command()
        .args([
            "--git-dir",
            path_str(bare),
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("refs/heads/{branch}"),
        ])
        .output()
        .unwrap();
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// A lease and publication must follow the effective destination, including a
/// composed rewrite whose decoy already holds the candidate [ORB-17686].
#[allow(
    clippy::print_stderr,
    reason = "the isolated row log reads the scenario name from stderr when this destination case fails"
)]
fn assert_effective_push_destination(sandbox: &Path, case: &str) {
    eprintln!("scenario: effective push destination {case}");
    let (fx, host) = fx_host(sandbox);
    let push_remote = fx.bare_repo("push.git");
    let fetch_remote = fx.forge.join("remote.git");
    assert_eq!(fx.remote_tip(BRANCH), fx.candidate, "{case}");
    assert_eq!(bare_tip(&push_remote, BRANCH), None, "{case}");
    if case == "composed" {
        let decoy = fx.bare_repo("decoy.git");
        fx.git(&["push", path_str(&decoy), BRANCH]);
        assert_eq!(
            bare_tip(&decoy, BRANCH).as_deref(),
            Some(fx.candidate.as_str())
        );
        fx.git(&[
            "push",
            path_str(&push_remote),
            &format!("{BASE}:refs/heads/{BRANCH}"),
        ]);
        fx.git(&[
            "config",
            &format!("url.{}.insteadOf", path_str(&decoy)),
            path_str(&push_remote),
        ]);
    }
    if case == "pushurl" {
        fx.git(&["config", "remote.origin.pushurl", path_str(&push_remote)]);
    } else {
        fx.git(&[
            "config",
            &format!("url.{}.pushInsteadOf", path_str(&push_remote)),
            path_str(&fetch_remote),
        ]);
    }
    if case == "composed" {
        assert_eq!(
            fx.git(&["remote", "get-url", "--push", "--all", "origin"]),
            path_str(&push_remote)
        );
    }
    // Neither the fetch remote nor the decoy satisfies the destination's lease.
    let leased = action_err(
        &host,
        "git_push",
        &json!({ "workspace_path": fx.repo, "branch": BRANCH, "lease_remote_sha": fx.candidate }),
    );
    assert!(
        leased.to_string().contains("push_lease_lost"),
        "{case}: {leased}"
    );
    assert_eq!(
        bare_tip(&push_remote, BRANCH).as_deref(),
        if case == "composed" {
            Some(fx.base_sha.as_str())
        } else {
            None
        },
        "{case}"
    );
    let pushed = action_ok(&host, "git_push", &fx.push_input());
    assert_eq!(
        pushed["decision"],
        if case == "composed" {
            "performed_fast_forward"
        } else {
            "performed_create"
        },
        "{case}"
    );
    assert_eq!(
        bare_tip(&push_remote, BRANCH).as_deref(),
        Some(fx.candidate.as_str()),
        "{case}"
    );
    // Reuse is truthful only after that destination itself holds the candidate.
    let reused = action_ok(&host, "git_push", &fx.push_input());
    assert_eq!(reused["decision"], "reused_current", "{case}: {reused}");
}

fn git_push_probes_composed_rewrite_destination_not_its_rewrite(sandbox: &Path) {
    assert_effective_push_destination(sandbox, "composed");
}

/// The fetch remote holding a candidate does not publish it to an empty push
/// destination [ORB-17671]. Each row owns a separate repository and forge.
fn git_push_publishes_to_effective_push_destination_not_fetch_remote(sandbox: &Path) {
    for case in ["pushurl", "pushInsteadOf"] {
        assert_effective_push_destination(sandbox, case);
    }
    // Several distinct push destinations are refused before any of them is written or reported as published.
    let (fx, host) = fx_host(sandbox);
    let first = fx.forge.join("push-one.git");
    let second = fx.forge.join("push-two.git");
    fx.bare_repo_at(&first);
    fx.bare_repo_at(&second);
    fx.git(&["config", "--add", "remote.origin.pushurl", path_str(&first)]);
    fx.git(&[
        "config",
        "--add",
        "remote.origin.pushurl",
        path_str(&second),
    ]);
    let refused = action_err(&host, "git_push", &fx.push_input());
    assert!(refused.to_string().contains("distinct effective push URLs"));
    assert_eq!(bare_tip(&first, BRANCH), None);
    assert_eq!(bare_tip(&second, BRANCH), None);
}

/// ORB-17671: a self-pointing effective push URL is refused even when the fetch URL names a real remote, including from a linked worktree that shares the primary checkout's Git common directory.
fn git_push_refuses_self_pointing_effective_push_url(sandbox: &Path) {
    for case in ["direct", "linked_worktree"] {
        let (fx, host) = fx_host(sandbox);
        fx.git(&["config", "remote.origin.pushurl", path_str(&fx.repo)]);
        let workspace = if case == "linked_worktree" {
            let linked = fx.forge.join("linked-worktree");
            fx.git(&["worktree", "add", "--detach", path_str(&linked)]);
            linked.canonicalize().unwrap()
        } else {
            fx.repo.clone()
        };
        let refused = action_err(
            &host,
            "git_push",
            &json!({"workspace_path": workspace, "branch": BRANCH}),
        );
        assert!(
            refused.to_string().contains("is this same repository"),
            "{case}: {refused}"
        );
        assert!(
            refused.to_string().contains("push URL"),
            "{case}: {refused}"
        );
    }
}

/// ORB-14717: a silent origin must not turn reviewed work into a candidate failure. Only a cached ref sharing ancestry can complete the handoff.
fn claimed_handoff_fetch_timeout_uses_only_a_related_cached_base(sandbox: &Path) {
    for cache in ["related", "missing", "unrelated"] {
        let (fx, host) = fx_host(sandbox);
        // A local upload-pack stalls without permitting any network transport from this test process.
        let silent = fx._root.path().join("silent-upload-pack");
        fs::write(&silent, "#!/bin/sh\nexec sleep 30\n").unwrap();
        fs::set_permissions(&silent, fs::Permissions::from_mode(0o755)).unwrap();
        fx.git(&["config", "remote.origin.uploadpack", path_str(&silent)]);
        let mut input = fx.claim_input();
        let validated = action_ok(&host, "claim_validate", &input);
        input["candidate"] = validated["candidate"].clone();
        input["validation"] = validated["validation"].clone();
        input["base_sync"] = json!("remote");
        input["git_timeouts"] = json!({"fetch": 1});
        let cached = format!("refs/remotes/origin/{BASE}");
        match cache {
            "missing" => {
                fx.git(&["update-ref", "-d", &cached]);
            }
            "unrelated" => {
                let tree = fx.git(&["rev-parse", "HEAD^{tree}"]);
                let orphan = fx.git(&["commit-tree", &tree, "-m", "unrelated"]);
                fx.git(&["update-ref", &cached, &orphan]);
            }
            _ => {}
        }
        let handoff = action(&host, "claim_handoff", &input);
        if cache == "related" {
            let handed = handoff.unwrap();
            assert_eq!(handed["handed_off"], true);
            assert_eq!(handed["base"], fx.base_sha);
            assert_eq!(handed["candidate"], fx.candidate);
            assert_eq!(locked(&host.handoffs).len(), 1);
        } else {
            let error = handoff.unwrap_err().to_string();
            assert!(error.contains("timed out after 1ms"), "{cache}: {error}");
            assert_eq!(
                ClaimFailureClass::of_step_failure(None, Some(&error)),
                Some(ClaimFailureClass::Transient),
                "{cache}: {error}"
            );
            assert!(host.handoffs().is_empty());
        }
        assert_eq!(fx.head(), fx.candidate, "the candidate stays intact");
    }
}

/// ORB-14717: a deleted remote base must refuse even with a usable cached ref. It says something different from an unavailable network.
fn claimed_handoff_missing_remote_ref_never_uses_the_cached_base(sandbox: &Path) {
    let (fx, host) = fx_host(sandbox);
    let mut input = json!({"workspace_path": fx.repo, "base_sync": "local"});
    let validated = action_ok(&host, "claim_validate", &input);
    input["candidate"] = validated["candidate"].clone();
    input["validation"] = validated["validation"].clone();
    input["base_sync"] = json!("remote");
    fx.remote_git(&["update-ref", "-d", &format!("refs/heads/{BASE}")]);
    let error = action_err(&host, "claim_handoff", &input).to_string();
    assert!(error.contains("couldn't find remote ref"), "{error}");
    assert_eq!(ClaimFailureClass::of_step_failure(None, Some(&error)), None);
    assert!(host.handoffs().is_empty());
}

fn remote_base_transport_retries_preserve_access_refusals(sandbox: &Path) {
    for (diagnostic, recovery, attempts, transient) in rows_by_name! {
        "Connection reset by peer" => (true, 2, false);
        "Could not resolve hostname fixture.invalid" => (false, 3, true);
        "Connection reset by peer" => (false, 3, true);
        "Permission denied (publickey). Connection closed" => (false, 1, false);
        "Authentication failed. Connection reset by peer" => (false, 1, false)
    } {
        let (fx, host) = fx_host(sandbox);
        let count = fx._root.path().join("fetch-attempts");
        let upload_pack = fx._root.path().join("upload-pack");
        fs::write(&count, "0").unwrap();
        fs::write(&upload_pack, format!(
            "#!/bin/sh\nn=$(cat '{}')\nn=$((n + 1))\necho $n > '{}'\nif [ '{}' = true ] && [ $n -gt 1 ]; then exec git-upload-pack '{}'; fi\necho '{}' >&2\nexit 1\n",
            count.display(), count.display(), recovery, fx.forge.join("remote.git").display(), diagnostic,
        )).unwrap();
        fs::set_permissions(&upload_pack, fs::Permissions::from_mode(0o755)).unwrap();
        fx.git(&["config", "remote.origin.uploadpack", path_str(&upload_pack)]);
        if !transient && !recovery {
            let mut input = json!({"workspace_path": fx.repo, "base_sync": "local"});
            let validated = action_ok(&host, "claim_validate", &input);
            input["candidate"] = validated["candidate"].clone();
            input["validation"] = validated["validation"].clone();
            input["base_sync"] = json!("remote");
            let error = action_err(&host, "claim_handoff", &input).to_string();
            assert!(error.contains(diagnostic), "{error}");
            assert_eq!(ClaimFailureClass::of_step_failure(None, Some(&error)), None);
            assert!(host.handoffs().is_empty());
        } else {
            let fetched =
                orbit_engine::fetch_remote_base(&orbit_common::Env::capture(), &fx.repo, BASE);
            if recovery {
                fetched.unwrap();
            } else {
                let error = fetched.unwrap_err().to_string();
                assert!(error.contains(diagnostic), "{error}");
                assert_eq!(
                    ClaimFailureClass::of_step_failure(None, Some(&error)),
                    Some(ClaimFailureClass::Transient),
                    "{error}"
                );
            }
        }
        assert_eq!(
            fs::read_to_string(&count)
                .unwrap()
                .trim()
                .parse::<usize>()
                .unwrap(),
            attempts,
            "{diagnostic}"
        );
    }
}

container_groups! {
    validation_environment_contracts => [missing_required_validation_tool_reports_its_search_path, validation_from_a_minimal_launcher_path_uses_the_login_shell_toolchain, a_missing_validation_tool_is_an_environment_failure],
    empty_validation_and_handoff_contracts => [required_validation_without_commands_is_a_no_op, claimed_validation_without_commands_is_a_recorded_no_op, claimed_handoff_carries_before_pr_evidence_only_for_its_candidate, claimed_handoff_without_logs_is_refused_when_commands_are_required],
    failure_handoff_contracts => [a_failure_handoff_releases_the_run_s_review_attempts_even_for_a_bundle, a_reviewer_timeout_preserves_its_candidate_and_requeues_without_blocking, an_external_evidence_handoff_holds_while_a_substantive_rejection_blocks, an_admission_refusal_for_held_evidence_stays_held_not_escalated, a_worktree_step_failure_ends_the_failure_hook_as_no_candidate, a_failure_before_the_worktree_checkpoint_releases_reviews_and_a_later_gap_is_refused],
}

test_groups! {
    pr_body_and_promotion_contracts => [pr_promote_records_the_pull_request_page_with_its_number, pr_open_appends_the_review_fixes_section_to_the_published_body],
    metadata_lag_pins_and_repair => [previous_published_head_metadata_lag_keeps_exact_delivery_and_review_pins, previous_published_head_metadata_lag_after_in_run_conflict_repair],
    pr_open_branch_identity => [pr_open_accepts_a_fresh_stacked_base_at_the_landing_tip, pr_open_refuses_a_stacked_base_already_merged_into_the_landing_branch, pr_open_judges_a_stacked_repair_by_its_own_marker_not_its_fixes_quote, pr_open_refuses_a_head_or_base_other_than_the_reviewed_candidate],
    pr_create_retry_contracts => [
        conflict_handoff_keeps_structured_conflict_details,
        failure_comments_keep_diagnostics_in_the_run,
        pr_open_permanent_create_failures_never_retry_or_look_up_again,
        pr_open_recovers_a_transient_create_and_reuses_an_ambiguously_created_pr,
        pr_open_stops_transient_creation_at_the_attempt_ceiling_in_the_create_phase,
        pr_open_refuses_a_reused_pr_targeting_another_base,
        a_failure_handoff_refuses_a_reused_pr_targeting_another_base
    ],
    pr_lookup_retry_contracts => [pr_open_retries_http_499_pr_views_and_stops_at_the_existing_attempt_ceiling, pr_lookup_retry_classification_preserves_refusals_and_nonmatching_tokens],
    pr_number_and_push_transports => [pr_open_preserves_provider_number_representations, fixture_push_guard_checks_all_effective_push_urls, fixture_push_refuses_non_file_transports_without_network],
    git_push_effective_destination_contracts => [git_push_publishes_to_effective_push_destination_not_fetch_remote, git_push_probes_composed_rewrite_destination_not_its_rewrite, git_push_refuses_self_pointing_effective_push_url],
    base_race_fresh_gates => [a_base_modified_merge_refusal_retries_the_same_candidate_on_fresh_evidence, a_base_race_refresh_refuses_unmet_gates_without_another_merge],
    base_race_candidate_identity => [a_base_race_refresh_refuses_a_changed_candidate_without_another_merge, an_already_merged_refresh_reconciles_without_another_merge_request],
    merge_refusal_bounds => [other_merge_refusals_fail_on_the_first_request, repeated_base_races_stop_at_the_attempt_ceiling_within_the_wait_budget],
    recovered_base_advances => [conflicting_base_advances_after_recovery_are_chased_until_the_bound, a_recovered_completion_rebase_follows_a_clean_base_advance_and_lands],
    review_checks_and_delivery => [a_failed_or_blocked_check_never_merges_and_the_task_stays_in_review, passing_checks_merge_the_reviewed_candidate_and_record_its_delivery, required_checks_the_head_has_not_reported_are_awaited_before_completion, blocked_completion_reports_only_measured_ancestry_without_stale_ci_provenance, a_running_non_required_check_stops_blocked_completion_without_auto_merge],
    review_fix_revalidation => [a_before_landing_fix_lands_under_its_lease_and_an_unreviewed_head_never_merges, a_failed_review_revalidation_rejects_and_preserves_both_commits, a_red_base_during_pr_revalidation_holds_the_task],
    review_repair_leases => [a_merged_lease_preserves_the_review_repair_and_any_other_move_loses_the_lease, a_conflicting_reviewed_pr_is_rebased_for_re_review_then_completes],
    claimed_validation_failures => [identityless_diagnostics_hold_only_for_matching_completed_runs, a_claimed_candidate_on_a_red_base_fails_typed_with_both_logs, a_claimed_candidate_that_cannot_reach_the_network_fails_transient, a_required_command_red_on_the_base_holds_the_task_without_a_pr],
    claimed_publication_and_merge_pins => [
        a_pr_claim_validates_before_publication_and_pins_after_it,
        active_linear_history_blocks_merge_only_repositories,
        private_vcs_reads_reject_unsafe_selectors_and_incomplete_answers,
        a_pr_merge_batch_lands_the_checked_head_at_its_pin,
        a_pr_merge_batch_waits_for_the_required_check_gate,
        a_pr_merge_batch_refuses_a_head_that_moved_after_its_freshness_check,
        a_pr_merge_batch_tells_a_lost_base_read_from_a_changed_base,
        a_pr_merge_batch_records_the_unmet_hold_beside_an_owed_criterion,
    ],
    supervisor_and_truncated_failures => [supervisor_stops_are_environment_failures_and_never_poison_the_base_cache, a_failure_only_the_truncated_middle_names_still_requires_candidate_repair],
    network_retry_and_cached_base => [
        a_network_flake_is_rerun_before_the_candidate_is_judged,
        network_inconclusive_candidate_with_stopped_base_reports_environment,
        remote_base_transport_retries_preserve_access_refusals,
        claimed_handoff_fetch_timeout_uses_only_a_related_cached_base,
        claimed_handoff_missing_remote_ref_never_uses_the_cached_base,
    ],
    linux_deferral_contracts => [a_claimed_leaf_replays_its_implementers_deferral_before_publication, a_deferral_that_is_not_the_sanctioned_case_fails_the_implement_step, a_documented_bubblewrap_deferral_is_accepted_and_replayed_before_delivery],
    macos_deferral_contracts => [a_documented_seatbelt_deferral_is_accepted_and_replayed_before_publication, a_macos_claimed_leafs_ps_denied_deferral_is_replayed_before_publication, a_seatbelt_and_ps_denied_deferral_is_replayed_like_a_single_sandboxs, a_required_pass_that_deferred_a_sandbox_path_is_an_environment_failure],
}

row_groups! { pull_ref_refusal_rows;
    pull_ref_identity_refusals => ["pull_ref_third", "pull_ref_third_after_old", "branch_missing", "branch_at_previous", "previous_unknown", "previous_empty"],
}

row_groups! { claimed_known_red_rows;
    claimed_known_red_equal_and_subset => ["equal", "subset"],
}

row_groups! { test known_red_coverage_rows;
    known_red_sandbox_notices => ["bubblewrap", "seatbelt", "deferred", "skip", "skipping-colon"],
    known_red_dropped_notices => ["skipping-space", "raw-refusal", "dropped-deferral", "dropped-skip"],
    known_red_replay_coverage => ["replay-with-notice", "replay-zero-tests", "replay-missing-count", "replay-missing-tool", "replay-executed"],
}

row_groups! { test pull_ref_refusal_rows;
    pull_ref_wait_and_review_refusals => ["previous_is_candidate", "persistent", "persistent_after_metadata", "time_cap", "review_mismatch", "ls_remote_fails"],
}

row_groups! { test claimed_known_red_rows;
    claimed_known_red_superset_and_disjoint => ["shared-plus-new", "disjoint-six-vs-one"],
}

#[test]
fn validation_repairs_and_logs() {
    isolated("validation_repairs_and_logs", |sandbox| {
        run_rows(
            sandbox,
            &scenario_rows![
                required_validation_bounds_diagnostics_and_retains_candidate_and_base_logs,
                a_failing_guard_without_a_test_identity_names_the_output_tail_in_the_step_error,
                a_failing_guard_quoting_control_plane_markers_stays_a_candidate_failure,
                required_validation_refuses_a_failing_candidate_until_a_committed_repair_passes,
                required_validation_cleans_its_python_cache_with_readonly_trash,
                required_validation_retains_reported_evidence_after_scratch_lifetime,
                printed_supervisor_notes_remain_candidate_failures_on_both_streams,
            ],
        );
    });
}

// Group wrappers whose rows manage their own fresh rows (containers and *_rows runners) are called directly: nesting in_fresh_row would deadlock on its process-wide scoped-env lock.
#[test]
fn validation_and_empty_handoffs() {
    isolated("validation_and_empty_handoffs", |sandbox| {
        validation_environment_contracts(sandbox);
        empty_validation_and_handoff_contracts(sandbox);
    });
}

#[test]
fn failure_and_implementation_handoffs() {
    isolated("failure_and_implementation_handoffs", |sandbox| {
        failure_handoff_contracts(sandbox);
        implementation_handoff_contracts(sandbox);
    });
}

#[test]
fn pull_ref_pins_and_identity() {
    isolated("pull_ref_pins_and_identity", |sandbox| {
        run_rows(
            sandbox,
            &scenario_rows![
                previous_published_head_pull_ref_lag_settles_with_exact_merge_pin,
                previous_published_head_absent_pull_ref_settles_with_exact_merge_pin,
            ],
        );
        pull_ref_identity_refusals(sandbox);
    });
}

#[test]
fn known_red_validation_and_subset() {
    isolated("known_red_validation_and_subset", |sandbox| {
        run_named_row(
            sandbox,
            "a_candidate_failing_only_known_red_tests_proceeds_and_records_them",
            a_candidate_failing_only_known_red_tests_proceeds_and_records_them,
        );
        claimed_known_red_equal_and_subset(sandbox);
    });
}

#[test]
fn merge_in_progress_contracts() {
    isolated("merge_in_progress_contracts", |sandbox| {
        merge_in_progress::merge_throttle_scenarios(sandbox);
        merge_in_progress::merge_in_progress_completion_scenarios(sandbox);
        merge_in_progress::merge_in_progress_refusal_scenarios(sandbox);
        merge_in_progress::merge_in_progress_batch_scenarios(sandbox);
    });
}

#[test]
fn merge_conflict_contracts() {
    isolated("merge_conflict_contracts", |sandbox| {
        merge_conflict::merge_conflict_recovery_scenarios(sandbox);
        merge_conflict::merge_conflict_refusal_scenarios(sandbox);
    });
}

#[test]
fn recovered_conflict_base_churn_holds_and_preserves_candidate() {
    isolated(
        "recovered_conflict_base_churn_holds_and_preserves_candidate",
        |_| {
            preparation::recovered_conflict_base_churn_holds_and_preserves_candidate();
        },
    );
}
