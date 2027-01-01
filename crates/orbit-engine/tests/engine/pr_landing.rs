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
pub(crate) mod host;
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
#[macro_use]
#[path = "pr_landing_fixture/table_macro.rs"]
mod table_macro;
#[path = "pr_landing_fixture/assertion.rs"]
mod assertion;
#[path = "pr_landing_fixture/command_evidence.rs"]
mod command_evidence;
#[path = "pr_landing_fixture/completion_recovery.rs"]
mod completion_recovery;
#[path = "pr_landing_fixture/deferral.rs"]
mod deferral;
#[path = "pr_landing_fixture/landing_step.rs"]
mod landing_step;
#[path = "pr_landing_fixture/local_tool.rs"]
mod local_tool;
#[path = "pr_landing_fixture/pipeline_run.rs"]
mod pipeline_run;
#[path = "pr_landing_fixture/review_record.rs"]
mod review_record;

use chrono::Utc;
use orbit_common::env_vars::ORBIT_EXEC_OUTPUT_CAPTURE_LIMIT_BYTES;
use orbit_common::process::run_bounded_capped;
use orbit_common::{Env, OrbitError, PrivateVcsFailureClass, RecoverableVcsConflict, test_env};
use orbit_engine::activity_job::{V2ActivityCatalog, load_activity_asset, load_job_asset};
use orbit_engine::{
    BaseSyncMode, BaselineHoldStatus, ClaimedKnownRed, DispatchError, ExecutionSettings,
    KnownRedUnconfirmed, RebaseRecoveryAttemptScope, TaskAutomationUpdate, baseline_hold_status,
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
use assertion::*;
use checkout::{
    Fixture, advance_remote_branch, commit_local, delete_remote_branch, git, merge_remote_head,
    open_pr_files, path_str, remote_ref,
};
use command_evidence::*;
use completion_recovery::*;
use deferral::*;
use host::{
    DeliveryHost, Res, action, action_err, action_ok, failed_validation_logs, failure_handoff_ok,
    failure_input, fx_host, fx_host_gate, fx_host_requiring, locked, open_ok, open_review, task,
    validate_err, validate_ok, validation_routes,
};
use isolation::{in_fresh_row, run_named_row, run_rows};
use landing_step::*;
use local_tool::*;
use pipeline_run::*;
use review_record::*;
use validation::{
    Gate, bwrap_notice, nextest_failures, ps_notice, reported_tests, seatbelt_notice,
};

pub(super) use absent_context::adopted_policy_cases;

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
/// Regression for ORB-14315: provider metadata may lag a verified lease-push, but both the merge mutation and review landing must keep the new exact SHA.
fn previous_published_head_metadata_lag_keeps_exact_delivery_and_review_pins(sandbox: &Path) {
    for (reviewed, stale_reads) in [(true, 2), (false, 1)] {
        let (fx, host, mut input, candidate) = fx_republished(sandbox);
        if !reviewed {
            rm_key(&mut input, "reviewed_head_sha");
        }
        let heads = scripted_heads(&fx.candidate, &candidate, stale_reads);
        let head_refs: Vec<_> = heads.iter().map(String::as_str).collect();
        fx.script_heads(&head_refs, Some(&candidate));
        let before = fx.status_reads();
        let completed = complete_ok(&host, &input);
        let merge = &completed["merge"];
        let waited = stale_reads * 5;
        fields!(merge, "lag"; "stale_head_observations" => stale_reads, "waited_seconds" => waited);
        assert_eq!(fx.status_reads() - before, stale_reads + 2);
        assert_eq!(fx.merge_requests(), squash(&candidate));
        assert_eq!(merge["delivery_evidence"]["head_sha"], candidate);
        status_is(&host, TaskStatus::Done, "metadata-lag");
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
            let cases = "persistent review_only time_cap third_head third_after_old \
                remote_missing remote_missing_branch_unknown remote_missing_branch_missing \
                remote_missing_branch_at_previous remote_moved_after_old review_mismatch \
                review_only_third no_checkpoint";
            for case in cases.split_whitespace() {
                assert_previous_head_refusal(sandbox, case, false);
            }
        },
    );
}

/// Regression for ORB-14663: after a verified lease-push, `refs/pull/<N>/head` may briefly name the previous head too.
fn previous_published_head_pull_ref_lag_settles_with_exact_merge_pin(sandbox: &Path) {
    for (meta_reads, pull_reads) in [(2, 2), (1, 2)] {
        assert_pull_ref_lag_settles(sandbox, meta_reads, pull_reads, |fx, candidate| {
            fx.remote_git(&["update-ref", "refs/pull/42/head", &fx.candidate]);
            scripted_heads(&fx.candidate, candidate, pull_reads).join("\n") + "\n"
        });
    }
}

/// Regression for ORB-23811: right after Orbit's own replacement push, `refs/pull/<N>/head` can be momentarily absent while the task branch already names the candidate. That absence is lag, so completion polls until the ref settles on the candidate.
fn previous_published_head_absent_pull_ref_settles_with_exact_merge_pin(sandbox: &Path) {
    assert_pull_ref_lag_settles(sandbox, 1, 1, |_fx, cand| format!("absent\n{cand}\n"));
}

/// Both lag observers are fail-closed: only the known previous head may be
/// retried, while the task branch is still at the candidate and within bounds.
#[allow(
    clippy::print_stderr,
    reason = "the isolated row log reads the scenario name from stderr when this refusal case fails"
)]
fn assert_previous_head_refusal(sandbox: &Path, case: &str, pull: bool) {
    let kind = if pull { "pull-ref" } else { "metadata" };
    eprintln!("scenario: {kind} {case}");
    let (fx, host, mut input, candidate) = fx_republished(sandbox);
    let (mut meta, mut pull_ref) = (vec![fx.candidate.clone()], vec![fx.candidate.clone()]);
    let mut remote = Some(if pull { &fx.candidate } else { &candidate }.clone());
    let (mut reads, mut code) = (1, "delivery_evidence_stale");
    if case.starts_with("remote_missing") {
        remote = None;
    }
    match case {
        "persistent" | "persistent_after_metadata" | "review_only" => {
            (input["max_wait_seconds"], reads) = (json!(240), 4);
            if case == "persistent_after_metadata" {
                meta.push(candidate.clone());
            } else if case == "review_only" {
                rm_key(&mut input, "published_head_sha");
                code = "review_gate_stale";
            }
        }
        "time_cap" => (input["max_wait_seconds"], reads) = (json!(8), 2),
        "third_head" | "review_only_third" => {
            meta = vec![fx.base_sha.clone()];
            if case == "review_only_third" {
                rm_key(&mut input, "published_head_sha");
                code = "review_gate_stale";
            }
        }
        "third_after_old" => {
            meta.push(fx.base_sha.clone());
            reads = 2;
        }
        "remote_missing" => (input["max_wait_seconds"], reads) = (json!(240), 4),
        "remote_missing_branch_unknown" => {
            rm_key(&mut input, "head");
            fx.write_forge("pr-head", "");
        }
        "remote_missing_branch_missing" | "branch_missing" => {
            fx.remote_git(&["update-ref", "-d", &format!("refs/heads/{BRANCH}")]);
        }
        "remote_missing_branch_at_previous" | "branch_at_previous" => {
            fx.remote_git(&["update-ref", &format!("refs/heads/{BRANCH}"), &fx.candidate]);
        }
        "remote_moved_after_old" => {
            meta.push(candidate.clone());
            pull_ref = vec![candidate.clone(), fx.candidate.clone()];
            reads = 2;
        }
        "review_mismatch" => {
            meta = vec![candidate.clone()];
            input["reviewed_head_sha"] = json!(fx.candidate);
            code = "review_gate_stale";
        }
        "no_checkpoint" | "previous_unknown" => rm_key(&mut input, "previous_published_head_sha"),
        "pull_ref_third" => pull_ref = vec![fx.base_sha.clone()],
        "pull_ref_third_after_old" => {
            pull_ref.push(fx.base_sha.clone());
            meta.push(fx.candidate.clone());
            reads = 2;
        }
        "previous_empty" => input["previous_published_head_sha"] = json!(""),
        "previous_is_candidate" => input["previous_published_head_sha"] = json!(&candidate),
        "ls_remote_fails" => {
            let bad = "/nonexistent/orbit-remote.git";
            fx.git(&["remote", "set-url", "origin", bad]);
        }
        _ => unreachable!("unknown head-refusal case {case}"),
    }
    let meta_refs: Vec<_> = meta.iter().map(String::as_str).collect();
    fx.script_heads(&meta_refs, remote.as_deref());
    if pull || case == "remote_moved_after_old" {
        fx.write_forge("remote-heads", pull_ref.join("\n") + "\n");
    }
    let before = fx.status_reads();
    let msg = complete_err(&host, &input);
    let absent = "pull ref 'refs/pull/42/head' is absent";
    let (extra, forbid): (&[&str], &[&str]) = match case {
        "remote_missing" => (
            &[absent, "after the bounded wait"],
            &["names the previous head"],
        ),
        "remote_missing_branch_missing" | "remote_missing_branch_at_previous" => {
            (&[absent, "and branch"], &["names the previous head"])
        }
        "remote_missing_branch_unknown" => (
            &[absent, "and the task branch is unknown"],
            &["names the previous head"],
        ),
        "persistent" | "persistent_after_metadata" | "time_cap" if pull => (
            &["remote head still names the previous head after the bounded wait"],
            &[],
        ),
        "branch_missing" | "branch_at_previous" if pull => (
            &["remote head still names the previous head and branch"],
            &[],
        ),
        _ => (&[], &[]),
    };
    has!(msg, case; code);
    has_all(&msg, extra, case);
    lacks_all(&msg, forbid, case);
    assert_eq!(fx.status_reads() - before, reads, "{case}");
    assert_nothing_landed(&fx, &host, TaskStatus::Review, case);
}

fn pull_ref_refusal_rows(test: &str, selected: &[&str]) {
    isolated(test, |sandbox| {
        for case in selected {
            assert_previous_head_refusal(sandbox, case, true);
        }
    });
}

fn previous_published_head_metadata_lag_after_in_run_conflict_repair(
    fx: &Fixture,
    host: &DeliveryHost,
) {
    fx.advance_base();
    fx.script_checks(&["dirty", "success"]);
    let cand = fx.candidate.as_str();
    fx.script_heads(&[cand, cand, "current"], Some(cand));
    fx.write_forge("remote-heads", "current\n");
    let mut input = fx.complete_ungated_input();
    input["max_wait_seconds"] = json!(60);
    let completed = complete_ok(host, &input);
    let repaired = fx.head();
    assert_ne!(repaired, fx.candidate);
    let merge = &completed["merge"];
    assert_eq!(merge["stale_head_observations"], 1);
    assert_eq!(merge["delivery_evidence"]["head_sha"], repaired);
    assert_landed_exactly(fx, host, &repaired, "repaired");
}

fn pr_open_recovers_a_transient_create_and_reuses_an_ambiguously_created_pr(sandbox: &Path) {
    for (outcome, calls, reused) in rows_by_name! {
        "gateway" => (vec!["pr list", "pr create", "pr list", "pr create", "pr view"], false);
        "applied_gateway" => (vec!["pr list", "pr create", "pr list", "pr view"], true)
    } {
        let (fx, host) = fx_host(sandbox);
        fx.script_creates(&[outcome, "success"]);
        let opened = open_ok(&fx, &host);
        fields!(opened, outcome; "pr_created" => !reused, "pr_reused" => reused);
        assert_eq!(opened["pr_number"], PR_NUMBER, "{outcome}");
        assert_eq!(fx.forge_calls(), calls, "{outcome}");
        assert_eq!(fx.forge_lines("created-prs").len(), 1, "{outcome}");
        assert_pr_open(&fx);
        assert!(host.comments(TASK_ID).is_empty());
    }
}

fn pr_open_refuses_a_reused_pr_targeting_another_base(sandbox: &Path) {
    for (case, live_base, needles) in rows_by_name! {
        "retargeted" => (Some("other-base"), &["pr reuse refused", "other-base", BASE][..]);
        "unknown" => (None, &["pr reuse refused", "did not report baseRefName"][..])
    } {
        let (fx, host) = fx_host(sandbox);
        fx.write_forge("pr-head", format!("{BRANCH}\n"));
        fx.write_forge("pr-base", format!("{}\n", live_base.unwrap_or(BASE)));
        if live_base.is_none() {
            fx.write_forge("omit-pr-base", "");
        }
        let msg = open_err(&fx, &host).to_string();
        has_all(&msg, needles, case);
        assert!(fx.forge_lines("created-prs").is_empty(), "{case}");
        let created = fx.forge_calls().iter().any(|call| call == "pr create");
        assert!(!created, "{case}: {msg}");
        status_is(&host, TaskStatus::InProgress, case);
    }
    let (fx, host) = fx_host(sandbox);
    open_pr_files(&fx);
    let opened = open_ok(&fx, &host);
    fields!(opened, "match"; "pr_created" => false, "pr_reused" => true);
    fields!(opened, "match"; "pr_number" => PR_NUMBER, "base" => BASE);
    assert!(fx.forge_lines("created-prs").is_empty());
}

fn a_failure_handoff_refuses_a_reused_pr_targeting_another_base(fx: &Fixture, host: &DeliveryHost) {
    fx.write_forge("pr-head", format!("{BRANCH}\n"));
    fx.write_forge("pr-base", "other-base\n");
    fx.write_repo("src/wip.txt", "blocked work\n");
    let failed = "required validation did not pass";
    let mut input = sync_handoff(fx, "validate", "pipeline_step_failed", failed);
    input["pipeline"]["sync_base"]["base_sha"] = json!(fx.base_sha);
    has!(handoff_err(host, &input), "reuse"; "pr reuse refused", "other-base");
    assert!(fx.forge_lines("created-prs").is_empty(), "no duplicate PR");
}

fn blocked_completion_reports_only_measured_ancestry_without_stale_ci_provenance(sandbox: &Path) {
    let stale_req = "does not establish that red required checks ran against a stale merge ref";
    let stale_forbid = "so any red required check ran against a stale merge ref";
    let curr_req = "does not establish which merge CI tested";
    let curr_forbid = "so this is a failure at the current candidate and base";
    for (case, advance, req, forbid) in rows_by_name! {
        "behind" => (true, &["commits behind base", stale_req][..], &[stale_forbid][..]);
        "current" => (false, &["is current with base", curr_req][..], &[curr_forbid][..])
    } {
        let (fx, host) = fx_open_review(sandbox);
        if advance {
            fx.advance_base();
        }
        fx.script_checks(&["failure"]);
        let err = complete_err(&host, &fx.complete_input());
        has_all(&err, req, case);
        lacks_all(&err, forbid, case);
        if advance {
            assert_no_merge_or_landing(&fx, &host, TaskStatus::Review, case);
        } else {
            assert_nothing_landed(&fx, &host, TaskStatus::Review, case);
        }
    }
}

fn pr_open_retries_http_499_pr_views_and_stops_at_the_existing_attempt_ceiling(sandbox: &Path) {
    let diag = "HTTP 499: 499 (https://api.github.com/graphql)";
    let (fx, host) = fx_host(sandbox);
    fx.script_pr_views(&[diag, "success"]);
    assert_eq!(open_ok(&fx, &host)["pr_created"], true);
    let calls = fx.forge_calls();
    assert_eq!(calls, ["pr list", "pr create", "pr view", "pr view"]);
    assert_eq!(fx.pr_view_reads(), 2);
    let (fx, host) = fx_host(sandbox);
    fx.script_pr_views(&[diag]);
    let error = open_err(&fx, &host);
    has!(error.to_string(), "http-499"; diag);
    let class = error.private_vcs_failure().map(|fail| fail.class);
    assert_eq!(class, Some(PrivateVcsFailureClass::TransientObservation));
    let calls = fx.forge_calls();
    let three_views = ["pr list", "pr create", "pr view", "pr view", "pr view"];
    assert_eq!(calls, three_views);
    assert_eq!(fx.pr_view_reads(), 3, "the existing three-attempt bound");
}

fn pr_lookup_retry_classification_preserves_refusals_and_nonmatching_tokens(sandbox: &Path) {
    let fx = Fixture::new(sandbox);
    let input = json!({"pr": "42", "workspace_path": path_str(&fx.repo)});
    let refusals = "HTTP 400: Bad Request|HTTP 401: Unauthorized|HTTP 403: Forbidden|\
        HTTP 404: Not Found|HTTP 409: Conflict|HTTP 410: Gone|HTTP 422: Unprocessable Entity|\
        HTTP 429: Too Many Requests|bad credentials|permission denied|\
        not accessible by integration|authentication required|SAML authorization required|\
        rate limit exceeded|HTTP 418: I'm a teapot|\
        HTTP 403: Resource not accessible by integration|HTTP 4990: Not a 499 status token|\
        https://api.github.com/graphql?status=499|Head sha can't be blank";
    for msg in refusals.split('|') {
        fx.script_pr_views(&[msg]);
        let err = run_vcs("pr.status", &input).unwrap_err();
        let expected = if msg.starts_with("HTTP 401") || msg == "bad credentials" {
            PrivateVcsFailureClass::Credential
        } else if msg.contains("Resource not accessible") {
            PrivateVcsFailureClass::Permission
        } else {
            PrivateVcsFailureClass::Other
        };
        let class = err.private_vcs_failure().unwrap().class;
        assert_eq!(class, expected, "{msg}");
        assert_eq!(fx.pr_view_reads(), 1, "{msg}: no retry");
    }
    fx.script_pr_views(&["HTTP 499: Bad credentials"]);
    let err = run_vcs("pr.status", &input).unwrap_err();
    let class = err.private_vcs_failure().unwrap().class;
    assert_eq!(class, PrivateVcsFailureClass::Transient);
    assert_eq!(fx.pr_view_reads(), 3);
    fx.script_pr_views(&["invalid_json"]);
    let err = run_vcs("pr.status", &input).unwrap_err();
    assert!(matches!(&err, OrbitError::Execution(_)) && err.private_vcs_failure().is_none());
    assert_eq!(fx.pr_view_reads(), 1, "an Orbit refusal is never retried");
    fx.script_merges(&["http_499"]);
    let merge_in = json!({
        "pr": "42", "workspace_path": path_str(&fx.repo), "reviewed_head_sha": fx.candidate,
        "commit_title": "fix: land the candidate [T1] (#42)", "commit_message": "Orbit-Task: T1",
    });
    has!(run_vcs("pr.merge", &merge_in).unwrap_err().to_string(), "pr.merge"; "HTTP 499");
    assert_eq!(fx.merge_requests().len(), 1, "merge is not retried");
    fx.script_pr_close_failure("HTTP 499: 499 (https://api.github.com/graphql)");
    let close_in =
        json!({"pr": "42", "comment": "superseded", "workspace_path": path_str(&fx.repo)});
    has!(run_vcs("pr.close", &close_in).unwrap_err().to_string(), "pr.close"; "HTTP 499");
    let closes = fx
        .forge_calls()
        .into_iter()
        .filter(|call| call == "pr close");
    assert_eq!(closes.count(), 1);
}

fn pr_open_stops_transient_creation_at_the_attempt_ceiling_in_the_create_phase(
    fx: &Fixture,
    host: &DeliveryHost,
) {
    fx.script_creates(&["gateway"]);
    let error = open_err(fx, host);
    assert_eq!(fx.forge_calls(), ["pr list", "pr create"].repeat(3));
    assert!(fx.forge_lines("created-prs").is_empty());
    assert_create_failure(host, &error, "HTTP 502: 502 Bad Gateway");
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
        let error = open_err(&fx, &host);
        assert_eq!(fx.forge_calls(), ["pr list", "pr create"], "{outcome}");
        assert!(fx.forge_lines("created-prs").is_empty(), "{outcome}");
        let reported = if outcome == "auth" {
            let hint = orbit_tools::github_auth::permission::permission_failure_hint();
            format!("{hint}: {diagnostic}")
        } else {
            diagnostic.to_string()
        };
        assert_create_failure(&host, &error, &reported);
        if outcome == "auth" {
            let class = error.private_vcs_failure().map(|fail| fail.class);
            assert_eq!(class, Some(PrivateVcsFailureClass::Permission));
        }
    }
}

fn failure_comments_keep_diagnostics_in_the_run(sandbox: &Path) {
    let settle_msg = "review_gate_blocked: verdict reject";
    let merge_msg = "merge refused: detailed diagnostic";
    let rows = rows_by_name! {
        "landing_review_gate_settle" =>
            ("review_gate_blocked", settle_msg, "landing_review_failure");
        "complete_pr" => ("pipeline_step_failed", merge_msg, "review_completion_failure")
    };
    for (step, code, diag, expected) in rows {
        let (fx, host) = fx_host(sandbox);
        host.set_status(TASK_ID, TaskStatus::Review);
        host.publish_pr(TASK_ID);
        let out = failure_handoff_ok(&fx, &host, step, code, diag);
        fields!(out, step; "decision" => expected, "failed_step_id" => step);
        fields!(out, step; "handoff_run_id" => RUN_ID, "pr_number" => PR_NUMBER);
        status_is(&host, TaskStatus::Review, step);
        assert_failure_comment(&last_comment(&host));
    }
    let (fx, host) = fx_host(sandbox);
    let git_dir = fx.git(&["rev-parse", "--absolute-git-dir"]);
    fs::create_dir_all(Path::new(&git_dir).join("rebase-merge")).unwrap();
    let out = failure_handoff_ok(&fx, &host, "sync_base", "pipeline_step_failed", "foreign");
    let ws = fx.repo.to_string_lossy();
    fields!(out, "foreign"; "decision" => "foreign_rebase_refused");
    assert_eq!(out["workspace_path"], ws.as_ref());
    assert_failure_comment(&last_comment(&host));
}

/// An owned rebase abort with no unmerged index entries reports the typed
/// activity input, including a path that contains `", "`. A failure that is
/// not a conflict reports none, even when its message names paths.
fn typed_conflict_paths_survive_an_aborted_rebase_without_unmerged_entries(sandbox: &Path) {
    let paths = ["docs/a, b.md", "src/lib.rs"];
    let split_message = format!("conflicting paths: {}", paths.join(", "));
    let (fx, host) = fx_host(sandbox);
    let out = handoff_after_cleared_rebase(&fx, &host, Some(&paths), &split_message);
    fields!(out, "typed"; "decision" => "blocked_conflict_pr", "failed_step_id" => "sync_base");
    fields!(out, "typed"; "conflicting_paths" => json!(paths));

    let (fx, host) = fx_host(sandbox);
    let other = "pipeline failed; conflicting paths: README.md, src/lib.rs";
    let out = handoff_after_cleared_rebase(&fx, &host, None, other);
    fields!(out, "other"; "decision" => "blocked_failure_pr", "failed_step_id" => "sync_base");
    fields!(out, "other"; "conflicting_paths" => json!([]));
}

fn conflict_handoff_keeps_structured_conflict_details(fx: &Fixture, host: &DeliveryHost) {
    let path = " 東京.rs ";
    let input = stopped_rebase_input(fx, path, "pipeline_step_failed", "rebase stopped");
    let out = handoff_ok(host, &input);
    fields!(out, "conflict"; "conflicting_paths" => json!([path]), "failed_step_id" => "sync_base");
    assert_eq!(out["handoff_run_id"], RUN_ID);
    let (_, note, decision) = last_status_event(host);
    assert!(note.unwrap().contains(path));
    let expected = TaskDecision::RunTransition {
        run_id: RUN_ID.into(),
        failure: None,
    };
    assert_eq!(decision, Some(expected));
    has!(assert_last_failure_comment(host), "conflict-comment"; "merge conflict");
}

fn passing_checks_merge_the_reviewed_candidate_and_record_its_delivery(
    fx: &Fixture,
    host: &DeliveryHost,
) {
    fx.script_checks(&["pending", "success"]);
    let opened = open_ok(fx, host);
    fields!(opened, "open"; "pr_created" => true, "pr_number" => PR_NUMBER);
    assert_pr_open(fx);
    host.set_status(TASK_ID, TaskStatus::Review);
    let completed = complete_ok(host, &fx.complete_input());
    let merge = &completed["merge"];
    assert!(merge["waited_seconds"].as_u64().unwrap() > 0 && fx.status_reads() >= 3);
    assert_eq!(fx.merge_requests(), squash(&fx.candidate));
    let landed = assert_merge_recorded(fx, host, merge, true, true, "passing");
    assert_ne!(landed, fx.base_sha, "the remote base advanced");
    assert_eq!(merge["delivery_evidence"]["merge_commit"], landed.as_str());
    let landing = &host.landings()[0];
    assert_eq!(landing.run_id, RUN_ID);
    assert_eq!(landing.task_ids, [TASK_ID]);
    assert_eq!(landing.pr_number, PR_NUMBER);
    assert_eq!(landing.base, BASE);
    let env = orbit_common::Env::capture();
    review_gate::fetch_landed_commit(&env, &fx.repo, &landed).unwrap();
    let landed_rev = review_gate::revision(&env, &fx.repo, &landed).unwrap();
    let cand_rev = review_gate::revision(&env, &fx.repo, &fx.candidate).unwrap();
    let base_rev = review_gate::revision(&env, &fx.repo, &fx.base_sha).unwrap();
    assert_eq!(landed_rev.tree, cand_rev.tree);
    let (repo, cand) = (&fx.repo, fx.candidate.as_str());
    let facts =
        review_gate::landed_candidate_facts(&env, repo, &landed_rev, cand, &base_rev.tree, 1);
    let facts = facts.unwrap();
    assert_eq!(facts.base_at_landing, base_rev);
    assert!(!facts.is_candidate_commit && (facts.parents, facts.span_commits) == (1, 1));
    assert_eq!(completed["completed_task_ids"], json!([TASK_ID]));
}

/// [ORB-14849] A before-landing review runs on the open PR.
fn a_before_landing_fix_lands_under_its_lease_and_an_unreviewed_head_never_merges(sandbox: &Path) {
    let landing_in = |fx: &Fixture, reviewed: &str| {
        let mut input = fx.complete_input();
        input["reviewed_head_sha"] = json!("");
        input["landing_reviewed_head_sha"] = json!(reviewed);
        input
    };
    let (fx, host) = fx_host(sandbox);
    pr_open_ok(&host, &fx.open_input("", ""));
    host.set_status(TASK_ID, TaskStatus::Review);
    fx.write_repo(FEATURE, "reviewed and fixed\n");
    fx.git(&["commit", "-am", "review: fix the change"]);
    let fix = fx.head();
    let push = |lease: &str| {
        let push_in = json!({
            "workspace_path": fx.repo, "job_run_id": RUN_ID,
            "completed_task_ids": [TASK_ID], "branch": BRANCH, "lease_remote_sha": lease,
        });
        action(&host, "git_push", &push_in)
    };
    has!(push(&fix).unwrap_err().to_string(), "lease"; "push_lease_lost");
    assert_eq!(fx.remote_tip(BRANCH), fx.candidate);
    let pushed = push(&fx.candidate).unwrap();
    assert_eq!(pushed["remote_sha_before"], fx.candidate);
    assert_eq!(fx.remote_tip(BRANCH), fix);
    let completed = complete_ok(&host, &landing_in(&fx, &fix));
    fields!(completed["merge"], "before-landing-fix"; "merged" => true);
    assert_eq!(fx.merge_requests(), squash(&fix));
    assert_eq!(host.landings()[0].reviewed_head_sha, fix);
    status_is(&host, TaskStatus::Done, "before-landing-fix");
    let (fx, host) = fx_host(sandbox);
    pr_open_ok(&host, &fx.open_input("", ""));
    host.set_status(TASK_ID, TaskStatus::Review);
    fx.commit("src/later.txt", "pushed after the review\n");
    has!(complete_err(&host, &landing_in(&fx, &fx.candidate)), "unreviewed"; fx.candidate.as_str());
    assert_no_merge_or_landing(&fx, &host, TaskStatus::Review, "unreviewed");
}

fn a_merged_lease_preserves_the_review_repair_and_any_other_move_loses_the_lease(sandbox: &Path) {
    for pipeline in ["task_pr_pipeline.yaml", "task_claimed_pr_pipeline.yaml"] {
        let modes = [
            ("squash", true),
            ("merge", true),
            ("squash", false),
            ("merge", false),
        ];
        for (method, delete_branch) in modes {
            let fx = Fixture::new(sandbox);
            let lease = fx.candidate.clone();
            let first = commit_local(&fx, "src/repair-a.txt", "repair a\n");
            let second = commit_local(&fx, "src/repair-b.txt", "repair b\n");
            merge_remote_head(&fx, &lease, method);
            if delete_branch {
                delete_remote_branch(&fx, BRANCH);
            }
            let host = landing_host(&fx, pipeline);
            let err = run_shipped_landing_push(&fx, &host, pipeline).unwrap_err();
            let evidence = format!("refs/heads/orbit-evidence/{BRANCH}");
            let ctx = format!("{pipeline} {method}");
            let pr = format!("pull request #{PR_NUMBER}");
            has!(err, &ctx; "review_repair_after_merge:", &pr, &first, &second, &evidence);
            lacks!(err, &ctx; "push_lease_lost");
            assert_eq!(remote_ref(&fx, &evidence).as_deref(), Some(second.as_str()));
            let head_ref = remote_ref(&fx, &format!("refs/heads/{BRANCH}"));
            let kept = (!delete_branch).then_some(lease.as_str());
            assert_eq!(head_ref.as_deref(), kept, "{ctx}");
            status_is(&host, TaskStatus::Blocked, &ctx);
            has!(assert_one_failure_comment(&host, &ctx), &ctx; "merged");
        }
        for merge_moved in [false, true] {
            let fx = Fixture::new(sandbox);
            let lease = fx.candidate.clone();
            let _repair = commit_local(&fx, "src/repair-a.txt", "repair a\n");
            if !merge_moved {
                open_pr_files(&fx);
            }
            let moved = advance_remote_branch(&fx, BRANCH);
            if merge_moved {
                assert_ne!(moved, lease);
                merge_remote_head(&fx, &moved, "squash");
                delete_remote_branch(&fx, BRANCH);
            }
            let host = landing_host(&fx, pipeline);
            assert_lease_lost(&fx, &host, pipeline, host.status(TASK_ID));
        }
    }
}

fn pr_open_preserves_provider_number_representations(sandbox: &Path) {
    let nums = [
        (json!(42), "42"),
        (json!(-1), "-1"),
        (json!("0042"), "0042"),
        (json!(u64::MAX), "18446744073709551615"),
    ];
    for reuse in [false, true] {
        for (number, expected) in &nums {
            let (fx, host) = fx_host(sandbox);
            let input = open_in(&fx);
            if reuse {
                pr_open_ok(&host, &input);
            }
            fx.write_forge("pr-number-json", number.to_string());
            let opened = action(&host, "pr_open", &input);
            if reuse && *expected == "-1" {
                let err = opened.unwrap_err();
                let bad = "invalid private automation VCS PR selector '-1'";
                assert!(matches!(err, OrbitError::InvalidInput(ref msg) if msg.contains(bad)));
                continue;
            }
            let opened = opened.unwrap();
            fields!(opened, expected; "pr_number" => *expected, "pr_reused" => reuse);
        }
    }
}

/// [ORB-16342] A draft pull request stops completion before any merge request, even when GitHub reports `BLOCKED` or `UNKNOWN` instead of `DRAFT`.
#[test]
#[allow(clippy::print_stderr)] // Name the draft or ready case in isolated child failure output.
fn a_draft_pull_request_stops_completion_before_any_merge_request() {
    isolated(
        "a_draft_pull_request_stops_completion_before_any_merge_request",
        |sandbox| {
            for state in ["BLOCKED", "UNKNOWN"] {
                eprintln!("scenario: draft {state}");
                let (fx, host) = fx_host(sandbox);
                fx.script_checks(&["success"]);
                fx.write_forge("draft-merge-state", state);
                open_review(&fx, &host);
                let mut input = fx.complete_input();
                input["max_wait_seconds"] = json!(0);
                let err = complete_err(&host, &input);
                has!(err, state; "still a draft");
                lacks!(err, state; "could not request");
                assert_eq!(fx.status_reads(), 1, "{state}: first read");
                assert_nothing_landed(&fx, &host, TaskStatus::Review, state);
            }
            eprintln!("scenario: ready");
            let (fx, host) = fx_open_review(sandbox);
            fx.script_checks(&["success"]);
            let completed = complete_ok(&host, &fx.complete_input());
            fields!(completed["merge"], "ready"; "merged" => true);
            assert_landed_exactly(&fx, &host, &fx.candidate, "ready");
        },
    );
}

fn a_failed_or_blocked_check_never_merges_and_the_task_stays_in_review(sandbox: &Path) {
    let failed = "status check 'test' failed";
    for (case, checks, refusal) in rows_by_name! {
        "failed required check" => (&["failure"][..], failed);
        "pending checks that then fail" => (&["pending", "failure"][..], failed);
        "required review outstanding" => (&["review_required"][..], "REVIEW_REQUIRED")
    } {
        let (fx, host) = fx_open_review(sandbox);
        fx.script_checks(checks);
        has!(complete_err(&host, &fx.complete_input()), case; refusal);
        assert_eq!(fx.status_reads(), checks.len(), "{case}");
        assert_nothing_landed(&fx, &host, TaskStatus::Review, case);
        assert!(host.completion_notes().is_empty(), "{case}");
    }
}

/// [ORB-16339] Completion without auto-fix reads a freshly pushed head as BLOCKED before the provider has queued any check.
fn required_checks_the_head_has_not_reported_are_awaited_before_completion(sandbox: &Path) {
    let unread = Some("required reviews or checks are not satisfied");
    let mal = Some("status check rollup is unreadable");
    let tout = Some("timed out after 10s");
    let null_app = &["unreported_null", "unreported_null", "success"][..];
    for (case, checks, policy, max_wait, reads, refusal) in rows_by_name! {
        "appears" => (&["unreported", "unreported", "success"][..], true, 30, 4, None);
        "never" => (&["unreported"][..], true, 10, 2, tout);
        "unreadable" => (&["unreported"][..], false, 60, 5, unread);
        "null appears" => (null_app, true, 30, 4, None);
        "null never" => (&["unreported_null"][..], true, 10, 2, tout);
        "malformed rollup" => (&["malformed_rollup"][..], true, 30, 1, mal)
    } {
        let (fx, host) = fx_open_review(sandbox);
        fx.script_checks(checks);
        if policy {
            fx.write_forge("gates", "test");
        }
        let mut input = fx.complete_input();
        input["max_wait_seconds"] = json!(max_wait);
        let result = action(&host, "pr_complete", &input);
        assert_eq!(fx.status_reads(), reads, "{case}: {result:?}");
        if let Some(refusal) = refusal {
            let err = result.expect_err(case).to_string();
            has!(err, case; refusal);
            if case == "never" {
                has!(err, case; "required checks the head has not reported: test");
            }
            assert_nothing_landed(&fx, &host, TaskStatus::Review, case);
        } else {
            let completed = result.unwrap_or_else(|err| panic!("{case}: {err}"));
            assert_eq!(completed["merge"]["waited_seconds"], 10, "{case}");
            assert_landed_exactly(&fx, &host, &fx.candidate, case);
        }
    }
}

/// [ORB-22486] A BLOCKED head whose only running check is not required by
/// readable policy stops at once; the rollup-only wait is owner landing only
/// and never arms auto-merge, pinned or not.
fn a_running_non_required_check_stops_blocked_completion_without_auto_merge(sandbox: &Path) {
    for pinned in [true, false] {
        let case = if pinned { "pinned" } else { "unpinned" };
        let (fx, host) = fx_open_review(sandbox);
        fx.script_checks(&["optional_pending"]);
        fx.write_forge("gates", "test");
        let mut input = fx.complete_input();
        if !pinned {
            for key in ["published_head_sha", "reviewed_head_sha"] {
                rm_key(&mut input, key);
            }
        }
        let err = action_err(&host, "pr_complete", &input);
        let unsat = DeliveryRefusal::RequirementsUnsatisfied;
        let refused =
            matches!(err, OrbitError::DeliveryRefused { refusal, .. } if refusal == unsat);
        assert!(refused, "{case}: {err}");
        assert_eq!(fx.status_reads(), 1, "{case}: stops on the first read");
        assert_nothing_landed(&fx, &host, TaskStatus::Review, case);
    }
}

// Batch merge of the checked head [ORB-15701]
fn active_linear_history_blocks_merge_only_repositories(fx: &Fixture, host: &DeliveryHost) {
    fx.write_forge("merge-only", "");
    fx.write_forge("required-rules", r#"[{"type":"required_linear_history"}]"#);
    let cap_in = json!({"workspace_path": fx.repo, "pr": "https://github.com/orbit/test/pull/42"});
    let caps = run_vcs("pr.merge_capabilities", &cap_in).unwrap();
    assert_eq!(caps["repository"]["requires_linear_history"], true);
    has!(merge_err(fx, host).to_string(), "linear"; "requires_linear_history=true");
    assert!(fx.merge_requests().is_empty());
}

fn private_vcs_reads_reject_unsafe_selectors_and_incomplete_answers(
    fx: &Fixture,
    _host: &DeliveryHost,
) {
    let ops = "pr.view pr.status pr.merge_capabilities pr.required_checks";
    let bad_prs = "--repo=x/github.com/a/b/pull/1|https://evil.test/github.com/a/b/pull/1| 42|\
        https://github.com/a/b/pull/1?x/2|https://github.com/a/b/pull/1#x/2|\
        https://github.com/a/b/c/pull/1";
    for op in ops.split(' ') {
        for pr in bad_prs.split('|') {
            let err = run_vcs(op, &json!({"workspace_path": fx.repo, "pr": pr})).unwrap_err();
            let invalid = matches!(err, OrbitError::InvalidInput(_));
            assert!(invalid, "{op} {pr}: {err}");
        }
    }
    for draft in [None, Some(Value::Null), Some(json!("false"))] {
        let mut view = json!({"state": "OPEN", "headRefOid": fx.candidate});
        if let Some(val) = draft {
            view["isDraft"] = val;
        }
        fx.write_forge("retrigger-view", view.to_string());
        let retrigger = json!({"workspace_path": fx.repo, "pr": "42", "head_sha": fx.candidate});
        let err = run_vcs("pr.retrigger_checks", &retrigger).unwrap_err();
        has!(err.to_string(), "draft"; "isDraft");
    }
    let dir = fx.forge.join("commit-ci").join(&fx.candidate);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("run_id"), "1").unwrap();
    fs::write(dir.join("jobs.json"), r#"{"total_count":1,"jobs":[]}"#).unwrap();
    for (count, expected) in [(2, "commit runs"), (1, "commit jobs")] {
        let runs = json!({"total_count": count, "workflow_runs": [{"id": 1}]}).to_string();
        fs::write(dir.join("runs.json"), runs).unwrap();
        let req = json!({"workspace_path": fx.repo, "commit": fx.candidate});
        let err = run_vcs("ci.commit_jobs", &req).unwrap_err().to_string();
        has!(err, expected; &format!("{expected} were incomplete"));
    }
}

fn a_pr_merge_batch_lands_the_checked_head_at_its_pin(fx: &Fixture, host: &DeliveryHost) {
    let merged = merge_ok(fx, host);
    assert_eq!(merged, json!({"merged": true, "strategy": "squash"}));
    assert_eq!(fx.merge_requests(), squash(&fx.candidate));
    assert_ne!(fx.remote_tip(BASE), fx.base_sha, "the remote base advanced");
    status_is(host, TaskStatus::Done, "batch-land");
}

/// A batch merge passes the same required-check gate as completion first:
/// with no policy and a check still running, no merge is sent.
fn a_pr_merge_batch_waits_for_the_required_check_gate(fx: &Fixture, host: &DeliveryHost) {
    fx.script_checks(&["policy"]);
    let rollup = concat!(
        r#"{"__typename":"CheckRun","name":"ci","status":"IN_PROGRESS","#,
        r#""conclusion":"","isRequired":false}"#,
    );
    fx.write_forge("policy-rollups", rollup);
    fx.write_forge("policy-merge-state", "CLEAN");
    has!(merge_err(fx, host).to_string(), "batch-gate"; "still has required checks pending");
    assert!(fx.merge_requests().is_empty());
    assert_eq!(fx.remote_tip(BASE), fx.base_sha);
    status_is(host, TaskStatus::Review, "batch-gate");
}

fn a_pr_merge_batch_refuses_a_head_that_moved_after_its_freshness_check(
    fx: &Fixture,
    host: &DeliveryHost,
) {
    fx.write_forge("push-before-merge", "");
    merge_err(fx, host);
    assert_ne!(fx.remote_tip(BRANCH), fx.candidate);
    assert_eq!(fx.merge_requests(), squash(&fx.candidate));
    assert_eq!(fx.remote_tip(BASE), fx.base_sha);
    assert_eq!(fx.forge_state("merged"), None);
    status_is(host, TaskStatus::Review, "moved-head");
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
        let (fx, host) = fx_approved_batch(sandbox);
        fx.write_forge("move-base", case);
        let err = merge_err(&fx, &host);
        let typed =
            matches!(&err, OrbitError::DeliveryRefused { refusal, .. } if *refusal == expected);
        assert!(typed, "{case}: {err:?}");
        has!(err.to_string(), case; needle, expected.error_code(), "no merge was sent");
        assert!(fx.merge_requests().is_empty(), "{case}");
        assert_eq!(fx.remote_tip(BASE), fx.base_sha, "{case}");
        status_is(&host, TaskStatus::Review, case);
    }
}

/// A batch merge keeps a task in review that owes a post-deploy criterion and
/// carries an unmet-criteria report, recording the hold once.
fn a_pr_merge_batch_records_the_unmet_hold_beside_an_owed_criterion(
    fx: &Fixture,
    host: &DeliveryHost,
) {
    use orbit_types::workflow::{UNMET_CRITERIA_HELD_EVENT, UNMET_CRITERIA_REPORTED_EVENT};
    locked(&host.owed_criteria).insert(TASK_ID.to_string(), vec![0]);
    let report = concat!(
        r#"{"run_id":"impl-run","criteria":[{"criterion":2,"status":"partial","#,
        r#""reason":"two hosts unread"}]}"#,
    );
    let entry = TaskHistoryEntry::new(Utc::now(), "system", UNMET_CRITERIA_REPORTED_EVENT)
        .with_note(Some(report.into()));
    locked(&host.history)
        .entry(TASK_ID.into())
        .or_default()
        .push(entry);
    let merged = merge_ok(fx, host);
    assert_eq!(merged, json!({"merged": true, "strategy": "squash"}));
    assert_ne!(fx.remote_tip(BASE), fx.base_sha, "the remote base advanced");
    status_is(host, TaskStatus::Review, "unmet-hold");
    let held: Vec<_> = host
        .history(TASK_ID)
        .into_iter()
        .filter(|ent| ent.event == UNMET_CRITERIA_HELD_EVENT)
        .collect();
    assert_eq!(held.len(), 1, "{held:?}");
    has!(held[0].note.as_deref().unwrap(), "held-note"; "criterion 2 partial");
    let notes = host
        .comments(TASK_ID)
        .iter()
        .filter(|cm| cm.message.contains("criterion 2 partial"))
        .count();
    assert_eq!(notes, 1);
}

fn a_base_modified_merge_refusal_retries_the_same_candidate_on_fresh_evidence(sandbox: &Path) {
    for (case, reviewed, checks) in rows_by_name! {
        "reviewed" => (true, &["success"][..]);
        "ungated but published" => (false, &["success"][..]);
        "pending on refresh" => (true, &["success", "pending", "success"][..])
    } {
        let (fx, host) = fx_host(sandbox);
        let published = open_for_completion(&fx, &host);
        fx.script_checks(checks);
        fx.script_merges(&["base_modified"]);
        let input = complete_in(&fx, reviewed);
        let completed = complete_with_logical_clock(&host, &input)
            .unwrap_or_else(|err| panic!("{case}: {err}"));
        let cond = format!("sha={} merge_method=squash", fx.candidate);
        assert_eq!(fx.merge_requests(), vec![cond.clone(), cond], "{case}");
        let fresh_reads = checks.len().max(2) - 1;
        let with_policy = base_race_forge_calls(&fx.candidate, checks);
        assert_eq!(fx.forge_calls()[published..], with_policy, "{case}");
        let merge = &completed["merge"];
        let landed = assert_merge_recorded(&fx, &host, merge, reviewed, true, case);
        let concurrent = fx.remote_parent(&landed);
        assert_ne!(concurrent, fx.base_sha, "{case}: the base raced ahead");
        assert_eq!(fx.remote_parent(&concurrent), fx.base_sha, "{case}");
        let waited = 5 * fresh_reads as u64;
        fields!(merge, case; "auto_merge_requested" => false, "waited_seconds" => waited);
    }
}

fn other_merge_refusals_fail_on_the_first_request(sandbox: &Path) {
    let base_422 = "Base branch was modified. Review and try the merge again. (HTTP 422)";
    for (outcome, diagnostic) in rows_by_name! {
        "policy" => ("Merge commits are not allowed on this repository. (HTTP 405)");
        "queue" => ("Changes must be made through the merge queue (HTTP 405)");
        "protection" => ("At least 1 approving review is required");
        "rate_limit_403" => ("API rate limit exceeded for user ID 42. (HTTP 403)");
        "rate_limit_429" => ("API rate limit exceeded for user ID 42. (HTTP 429)");
        "auth" => ("Resource not accessible by integration (HTTP 403)");
        "head_modified" => ("Head branch was modified. Review and try the merge again. (HTTP 409)");
        "base_modified_422" => (base_422);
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
        let (fx, host) = fx_open_review(sandbox);
        fx.script_merges(&[outcome]);
        let msg = complete_err(&host, &fx.complete_input());
        has!(msg, outcome; "could not request squash merge", diagnostic);
        assert_eq!(fx.merge_requests().len(), 1, "{outcome}: no retry");
        assert_eq!(fx.status_reads(), 1, "{outcome}: no refresh read");
        assert_eq!(fx.forge_state("merged"), None, "{outcome}");
        assert_no_merge_or_notes(&host, outcome);
        assert!(has_merge_prov(&host));
        test_env::record_scenario_pass(&format!("merge-refusal-{outcome}"));
    }
    for (outcome, diagnostic) in [
        ("server_error", "Server Error (HTTP 502)"),
        ("decode", "unexpected end of JSON input"),
        ("decode_truncated", "unexpected end of JSON input"),
    ] {
        ambiguous_reconciliation_refuses(sandbox, outcome, diagnostic);
    }
}

/// Each uncertain merge outcome, with its original diagnostic, runs the same
/// evidence matrix: an unmerged, mismatched or unreadable reconciliation read
/// keeps the failure, with one merge request and at most one further read.
fn ambiguous_reconciliation_refuses(sandbox: &Path, outcome: &str, diagnostic: &str) {
    let cases = "open closed contradictory missing_merge_commit missing_merge_time \
        malformed_merge_time malformed_merge_commit missing_head missing_state head branch \
        base pr_number repository missing_identity missing_base_pin missing_head_pin \
        missing_candidate_pin read_auth read_502 read_invalid zero_budget";
    for case in cases.split_whitespace() {
        let (fx, host) = fx_open_review(sandbox);
        fx.script_merges(&[outcome]);
        let mut evidence = json!({
            "number": 42, "url": "https://github.com/orbit/test/pull/42", "state": "MERGED",
            "mergedAt": "2026-11-05T08:24:36Z", "mergeCommit": {"oid": fx.candidate},
            "headRefName": BRANCH, "headRefOid": fx.candidate, "baseRefName": BASE,
        });
        match case {
            "open" | "closed" => {
                evidence["state"] = json!(if case == "open" { "OPEN" } else { "CLOSED" });
                (evidence["mergedAt"], evidence["mergeCommit"]) = (Value::Null, Value::Null);
            }
            "contradictory" => evidence["state"] = json!("CLOSED"),
            "missing_merge_commit" => evidence["mergeCommit"] = Value::Null,
            "missing_merge_time" => evidence["mergedAt"] = Value::Null,
            "malformed_merge_time" => evidence["mergedAt"] = json!("not a timestamp"),
            "malformed_merge_commit" => evidence["mergeCommit"] = json!({"oid": "not a commit"}),
            "missing_head" => evidence["headRefOid"] = Value::Null,
            "missing_state" => rm_key(&mut evidence, "state"),
            "head" => evidence["headRefOid"] = json!(fx.base_sha),
            "branch" => evidence["headRefName"] = json!("other-branch"),
            "base" => evidence["baseRefName"] = json!("other-base"),
            "pr_number" => evidence["number"] = json!(43),
            "repository" => evidence["url"] = json!("https://github.com/other/repo/pull/42"),
            "missing_identity" => rm_key(&mut evidence, "url"),
            "read_auth" => fx.write_forge("reconcile-error", "gh: Bad credentials (HTTP 401)"),
            "read_502" => fx.write_forge("reconcile-error", "gh: Server Error (HTTP 502)"),
            "read_invalid" => evidence = json!("not PR metadata"),
            "zero_budget" | "missing_base_pin" | "missing_head_pin" | "missing_candidate_pin" => {}
            _ => unreachable!(),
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
            rm_key(&mut input, pin);
        }
        let err = complete_err(&host, &input);
        let ctx = format!("{outcome} {case}");
        has!(err, &ctx; diagnostic, "read-only reconciliation was inconclusive");
        assert_eq!(fx.merge_requests(), squash(&fx.candidate), "{case}");
        let one_read = case == "zero_budget" || missing_pin.is_some();
        let expected_reads = 2 - usize::from(one_read);
        assert_eq!(fx.status_reads(), expected_reads, "{case}");
        assert_no_merge_or_notes(&host, case);
        let started = orbit_types::workflow::PR_COMPLETION_MUTATION_STARTED_EVENT;
        assert_eq!(history_events(&host, started).len(), 1, "{case}");
        assert_eq!(fx.head(), fx.candidate, "{case}: no rewrite");
        assert!(has_merge_prov(&host));
        test_env::record_scenario_pass(&format!(
            "ambiguous-reconciliation-refused-{outcome}-{case}"
        ));
    }
}

fn a_base_race_refresh_refuses_a_changed_candidate_without_another_merge(sandbox: &Path) {
    let ok = "success";
    let retarget = "base_modified+retargeted";
    let merged_other = "base_modified+merged_other_head";
    assert_refresh_refuses(
        sandbox,
        &rows_by_name! {
            "moved head" => (true, "base_modified+head_moved", ok, "headRefOid");
            "moved head, ungated" => (false, "base_modified+head_moved", ok, "headRefOid");
            "repointed base" => (true, retarget, ok, "baseRefName");
            "repointed base, ungated" => (false, retarget, ok, "baseRefName");
            "other head merged" => (true, merged_other, ok, "headRefOid");
            "closed" => (true, "base_modified", "closed", "closed without being merged");
            "contradictory" => (true, "base_modified", "contradictory", "contradictory merge state")
        },
    );
}

fn a_base_race_refresh_refuses_unmet_gates_without_another_merge(sandbox: &Path) {
    let no_method = "no permitted merge method";
    assert_refresh_refuses(
        sandbox,
        &rows_by_name! {
            "failed checks" => (true, "base_modified", "failure", "status check 'test' failed");
            "review required" => (false, "base_modified", "review_required", "REVIEW_REQUIRED");
            "policy disallowed" => (true, "base_modified+policy_disallowed", "success", no_method);
            "conflict on a reviewed head" => (true, "base_modified", "dirty", "review_gate_stale")
        },
    );
}

fn an_already_merged_refresh_reconciles_without_another_merge_request(sandbox: &Path) {
    let cases = "server_error server_error:unreviewed internal_error bad_gateway unavailable \
        gateway_timeout empty_error_body decode decode_truncated base_modified";
    for row in cases.split(' ') {
        let (kind, reviewed) = (
            row.trim_end_matches(":unreviewed"),
            !row.ends_with("unreviewed"),
        );
        let outcome = &format!("{kind}+merged");
        let (fx, host) = fx_open_review(sandbox);
        fx.script_merges(&[outcome]);
        let completed = complete_ok(&host, &complete_in(&fx, reviewed));
        assert_eq!(fx.merge_requests(), squash(&fx.candidate), "{outcome}");
        assert_eq!(fx.status_reads(), 2, "{outcome}: exactly one fresh read");
        assert_eq!(fx.forge_calls().last().unwrap(), "pr view");
        let started = orbit_types::workflow::PR_COMPLETION_MUTATION_STARTED_EVENT;
        let muts = history_events(&host, started);
        assert_eq!(muts.len(), 1, "{outcome}: durable mutation intent");
        let prov: Value = serde_json::from_str(muts[0].note.as_ref().unwrap()).unwrap();
        fields!(prov, outcome; "head_sha" => fx.candidate.as_str(), "pr_number" => PR_NUMBER);
        assert_merge_recorded(&fx, &host, &completed["merge"], reviewed, false, outcome);
        test_env::record_scenario_pass(&format!("reconciled-{outcome}-reviewed-{reviewed}"));
    }
}

fn repeated_base_races_stop_at_the_attempt_ceiling_within_the_wait_budget(sandbox: &Path) {
    for (case, max_wait, requests, refusal) in rows_by_name! {
        "attempt ceiling" => (30, 3, "attempt 3 of 3");
        "zero budget" => (0, 1, "timed out after 0s");
        "budget spent by the wait" => (5, 1, "timed out after 5s")
    } {
        let (fx, host) = fx_open_review(sandbox);
        fx.script_merges(&["base_modified"; 4]);
        let mut input = fx.complete_input();
        input["max_wait_seconds"] = json!(max_wait);
        let msg = complete_err(&host, &input);
        let att = format!("attempt {requests} of 3");
        has!(msg, case; refusal, BASE_MODIFIED, &att, "stays in review");
        assert_eq!(fx.merge_requests().len(), requests, "{case}");
        assert_eq!(fx.status_reads(), requests, "{case}: one read per request");
        assert_eq!(fx.forge_state("merged"), None, "{case}");
        assert_no_merge_or_notes(&host, case);
    }
}

// Reviewed-candidate binding at publication
fn pr_open_accepts_a_fresh_stacked_base_at_the_landing_tip(fx: &Fixture, host: &DeliveryHost) {
    fx.git(&["branch", "main", &fx.base_sha]);
    fx.git(&["push", "origin", "main"]);
    assert_eq!(fx.remote_tip(BASE), fx.remote_tip("main"));
    let mut input = open_in(fx);
    input["landing_branch"] = json!("main");
    assert_eq!(pr_open_ok(host, &input)["pr_created"], true);
    assert_eq!(pr_base(fx).as_deref(), Some(BASE));
    assert_eq!(pr_head(fx).as_deref(), Some(BRANCH));
    input["pr_number"] = json!(PR_NUMBER);
    action_ok(host, "pr_promote", &input);
    status_is(host, TaskStatus::Review, "stacked-base");
    assert!(host.comments(TASK_ID).is_empty());
}

fn pr_promote_records_the_pull_request_page_with_its_number(fx: &Fixture, host: &DeliveryHost) {
    let mut input = open_in(fx);
    let opened = pr_open_ok(host, &input);
    let pr_url = opened["pr_url"].as_str().unwrap();
    assert!(pr_url.starts_with("https://"), "{opened}");
    (input["pr_number"], input["pr_url"]) = (opened["pr_number"].clone(), json!(pr_url));
    action_ok(host, "pr_promote", &input);
    status_is(host, TaskStatus::Review, "promote");
    let expected = ExternalRef {
        system: GITHUB_PR_EXTERNAL_REF_SYSTEM.into(),
        id: PR_NUMBER.into(),
        url: Some(pr_url.into()),
    };
    assert_eq!(host.task(TASK_ID).external_refs, vec![expected]);
    let unlinked = host_in_progress(fx);
    input["pr_url"] = json!("javascript:alert(1)");
    action_ok(&unlinked, "pr_promote", &input);
    let refs = unlinked.task(TASK_ID).external_refs;
    assert_eq!(refs.len(), 1, "{refs:?}");
    assert_eq!(refs[0].id, PR_NUMBER);
    assert_eq!(refs[0].url, None);
}

fn pr_open_refuses_a_stacked_base_already_merged_into_the_landing_branch(sandbox: &Path) {
    let mut fx = Fixture::new(sandbox);
    fx.git(&["branch", "main", &fx.base_sha]);
    fx.advance_base_and_rebase();
    (fx.base_sha, fx.candidate) = (fx.local_tip(BASE), fx.head());
    fx.git(&["checkout", "main"]);
    fx.git(&["merge", "--no-ff", BASE, "-m", "Merge stacked base"]);
    fx.git(&["push", "origin", "main"]);
    fx.git(&["checkout", BRANCH]);
    assert_ne!(fx.base_sha, fx.remote_tip("main"));
    let host = host_in_progress(&fx);
    let mut input = open_in(&fx);
    (input["landing_branch"], input["pr_number"]) = (json!("main"), json!(PR_NUMBER));
    for phase in ["pr_open", "pr_promote"] {
        has!(action_err(&host, phase, &input).to_string(), phase; "already landed");
        status_is(&host, TaskStatus::InProgress, phase);
    }
    assert!(fx.forge_calls().is_empty());
    assert_one_failure_comment(&host, "the same handoff phase is recorded once");
}

fn pr_open_judges_a_stacked_repair_by_its_own_marker_not_its_fixes_quote(sandbox: &Path) {
    const ORIGINAL: &str = "feat: original [ORB-21284]";
    const REPAIR: &str = "fix: first repair [ORB-21300]";
    let repair_msg =
        format!("{REPAIR}\n\nFixes: 5cac195ba9ab (\"{ORIGINAL}\")\nRegression-From: ORB-21284");
    let commit_msg = |fx: &Fixture, file: &str, body: &str, msg: &str| {
        fx.write_repo(file, body);
        fx.git(&["add", file]);
        fx.git(&["commit", "-m", msg]);
    };
    for (case, landed) in [("repair unmerged", false), ("repair landed", true)] {
        let mut fx = Fixture::new(sandbox);
        fx.git(&["branch", "main", &fx.base_sha]);
        fx.git(&["checkout", "main"]);
        commit_msg(&fx, "original.txt", "original\n", ORIGINAL);
        if landed {
            commit_msg(&fx, "repair.txt", "repaired\n", REPAIR);
        }
        fx.git(&["push", "origin", "main"]);
        fx.git(&["checkout", BASE]);
        commit_msg(&fx, "payload.txt", "repaired\n", &repair_msg);
        fx.git(&["push", "origin", BASE]);
        fx.git(&["checkout", BRANCH]);
        fx.rebase_candidate();
        let host = host_in_progress(&fx);
        let mut input = open_in(&fx);
        input["landing_branch"] = json!("main");
        if landed {
            let err = pr_open_err(&host, &input);
            has!(err, case; "already landed", "[ORB-21300]");
            lacks!(err, case; "[ORB-21284]");
            assert!(fx.forge_calls().is_empty(), "{case}");
        } else {
            assert_eq!(pr_open_ok(&host, &input)["pr_created"], true, "{case}");
            assert_eq!(pr_base(&fx).as_deref(), Some(BASE), "{case}");
        }
    }
}

fn pr_open_refuses_a_head_or_base_other_than_the_reviewed_candidate(sandbox: &Path) {
    for case in ["unreviewed commit on the head", "rebased onto another base"] {
        let (fx, host) = fx_host(sandbox);
        let (rev_head, rev_base) = if case == "unreviewed commit on the head" {
            fx.commit("src/unreviewed.txt", "later edit\n");
            (fx.candidate.clone(), fx.base_sha.clone())
        } else {
            let reviewed_base = fx.base_sha.clone();
            fx.advance_base_and_rebase();
            (fx.head(), reviewed_base)
        };
        let base_sha = fx.local_tip(BASE);
        let mut input = fx.open_input(&rev_head, &rev_base);
        input["base_sha"] = json!(base_sha);
        has!(pr_open_err(&host, &input), case; "review_gate_stale");
        assert!(fx.forge_calls().is_empty(), "{case}: forge never asked");
        assert_eq!(pr_head(&fx), None, "{case}: no PR exists");
        assert_one_failure_comment(&host, case);
        status_is(&host, TaskStatus::InProgress, case);
        let mut current = fx.open_input(&fx.head(), &base_sha);
        current["base_sha"] = json!(base_sha);
        let opened = action(&host, "pr_open", &current)
            .unwrap_or_else(|err| panic!("{case}: current candidate: {err}"));
        assert_eq!(opened["pr_created"], true, "{case}");
        assert_pr_open(&fx);
    }
}

/// [ORB-13989] The settled review's "Review fixes" section is published with the PR it explains: appended to a body the run supplied, and to the body Orbit generates when none was supplied.
fn pr_open_appends_the_review_fixes_section_to_the_published_body(sandbox: &Path) {
    let section = "## Review fixes\n\n- `F1` [high] Missing guard — added the guard";
    for supplied in [Some("Operator-written body."), None] {
        let (fx, host) = fx_host(sandbox);
        let mut input = open_in(&fx);
        input["review_fixes"] = json!(section);
        if let Some(body) = supplied {
            input["body"] = json!(body);
        }
        assert_eq!(pr_open_ok(&host, &input)["pr_created"], true);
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
fn required_validation_refuses_a_failing_candidate_until_a_committed_repair_passes(
    fx: &Fixture,
    host: &DeliveryHost,
) {
    let fmt_check = concat!(
        r#"printf '%s' '{"schema_version":1,"selection":{"packages":["fixture"]},"tests_run":1}'"#,
        " > \"$ORBIT_VALIDATION_SUMMARY\";\n",
        "test ! -e src/feature.txt || grep -qx formatted src/feature.txt || ",
        "{ echo 'src/feature.txt: not formatted' >&2; exit 3; }",
    );
    host.require_commands(&["echo suite-ok", fmt_check]);
    let remote_before = fx.remote_tip(BRANCH);
    let msg = validate_err(fx, host);
    let log1 = format!("validation/{RUN_ID}/1.json");
    has!(msg, "failing"; "required validation", &fx.candidate, "exit 3", &log1);
    has!(msg, "failing"; "failure was not reproduced");
    lacks!(msg, "failing"; "candidate introduced");
    assert!(!baseline_red(&msg), "{msg}");
    let ok = log0(host);
    fields!(ok, "ok"; "command" => "echo suite-ok", "exit_code" => 0, "output" => "suite-ok");
    let failed = host.run_log("1.json");
    let path_var = std::env::var("PATH").unwrap();
    let out = format!("src/feature.txt: not formatted\nRequired validation PATH={path_var}");
    fields!(failed, "failed"; "exit_code" => 3, "tested_head" => fx.candidate.as_str());
    fields!(failed, "failed"; "base_sha" => fx.base_sha.as_str(), "failure_kind" => "candidate");
    assert_eq!(failed["output"], out);
    assert_eq!(failed["baseline"]["decision"], "passed");
    let base_log = host.run_log("1.baseline.json");
    assert_eq!(base_log["exit_code"], 0, "the base ran the same command");
    fields!(base_log["summary"], "base"; "selection" => failed["summary"]["selection"]);
    assert_eq!(base_log["summary"]["tests_run"], 1);
    assert_eq!(fx.remote_tip(BRANCH), remote_before, "nothing was pushed");
    fx.write_repo(FEATURE, "formatted\n");
    has!(validate_err(fx, host), "dirty"; "staged, tracked, or untracked changes");
    fx.git(&["commit", "-am", "format feature"]);
    let repaired = fx.head();
    let validated = validate_ok(fx, host);
    fields!(validated, "repaired"; "decision" => "passed", "tested_head" => repaired.as_str());
    assert_eq!(validated["commands"], json!(["echo suite-ok", fmt_check]));
    assert_eq!(validated["validation"].as_array().unwrap().len(), 2);
    let log = host.run_log("1.json");
    fields!(log, "retry"; "exit_code" => 0, "tested_head" => repaired.as_str());
    let attempt = &log["timing"]["attempts"][0];
    assert!(attempt["process_ms"].is_u64());
    assert_eq!(attempt["admission_waits"]["deadline_extension_ms"], 0);
    let empty_phase = json!({"compile_ms": null, "test_ms": null, "package_timings": null});
    assert_eq!(attempt["phase_timings"], empty_phase);
    assert!(log0(host)["timing"]["attempts"][0]["phase_timings"].is_null());
    let measured = concat!(
        r#"printf '%s' '{"schema_version":1,"selection":{"packages":["fixture"]},"tests_run":1,"#,
        r#""compile_ms":11,"test_ms":22,"package_timings":[{"package":"fixture","#,
        r#""compile_ms":11,"test_ms":22}]}' > "$ORBIT_VALIDATION_SUMMARY""#,
    );
    host.require_commands(&[measured]);
    validate_ok(fx, host);
    let phase = &log0(host)["timing"]["attempts"][0]["phase_timings"];
    fields!(phase, "measured"; "compile_ms" => 11, "test_ms" => 22);
    let hash = sha256_hex(&serde_json::to_vec(&failed).unwrap());
    let attempt_log = format!("validation/{RUN_ID}/attempts/{hash}.json");
    assert_eq!(host.validation_log(TASK_ID, &attempt_log), failed);
}

fn required_validation_cleans_its_python_cache_with_readonly_trash(
    sandbox: &Path,
    fx: &Fixture,
    host: &DeliveryHost,
) {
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
    assert_eq!(validate_ok(fx, host)["decision"], "passed");
    let log = log0(host);
    let cache = Path::new(log["output"].as_str().unwrap());
    let outside = cache.is_absolute() && !cache.starts_with(&fx.repo);
    assert!(outside && !cache.exists(), "{cache:?}");
    assert!(!fx.repo.join("__pycache__").exists());
    fx.write_repo("fixture.pyc", "intentional fixture");
    has!(validate_err(fx, host), "dirty-pyc"; "staged, tracked, or untracked changes");
    let kept = fs::read(fx.repo.join("fixture.pyc")).unwrap();
    assert_eq!(kept, b"intentional fixture");
}

fn required_validation_retains_reported_evidence_after_scratch_lifetime(sandbox: &Path) {
    let fx = Fixture::new(sandbox);
    let script = sandbox.join("report-evidence.py");
    let source = sandbox.join("raw-failure.log");
    let observed = sandbox.join("evidence-directory");
    let raw = evidence_raw_log();
    fs::write(&source, &raw).unwrap();
    fs::write(
        &script,
        include_str!("pr_landing_fixture/report_evidence.py"),
    )
    .unwrap();
    let mut measurements = Vec::new();
    for route in ["candidate_validate", "claim_validate"] {
        let is_cand = route == "candidate_validate";
        let (log_path, base_path) = log_paths(route);
        for mode in EVIDENCE_MODES.split_whitespace() {
            let ctx = format!("{route}/{mode}");
            let reported = reported_evidence_bytes(mode, &raw);
            let boundary = mode.starts_with("partial-")
                || matches!(mode, "secret-complete" | "malformed-secret");
            let boundary_src = sandbox.join("boundary-source.log");
            fs::write(&boundary_src, &reported).unwrap();
            let host = host_in_progress(&fx);
            *locked(&host.fail_evidence_writes) = mode == "unknown-write";
            if mode == "foreign-owner" {
                locked(&host.tasks).get_mut(TASK_ID).unwrap().job_run_id =
                    Some("foreign-run".into());
            }
            let src_path = if boundary { &boundary_src } else { &source };
            let (script_at, observed_at) = (script.display(), observed.display());
            let src_at = src_path.display();
            let cmd = format!("python3 '{script_at}' {mode} '{src_at}' '{observed_at}'");
            host.require_commands(&[&cmd]);
            let input = route_input(&fx, route);
            let outcome = action(&host, route, &input);
            if mode == "foreign-owner" && is_cand {
                has!(outcome.unwrap_err().to_string(), &ctx; "does not own");
                assert!(locked(&host.artifacts).is_empty());
                continue;
            }
            if matches!(mode, "both" | "partial-both") {
                fields!(outcome.unwrap(), &ctx; "decision" => "passed_with_known_red");
            } else {
                has!(outcome.unwrap_err().to_string(), &ctx; "exit 3");
            }
            if mode == "partial-both" {
                let again = action_ok(&host, route, &input);
                fields!(again, &ctx; "decision" => "passed_with_known_red");
            }
            assert!(!Path::new(&fs::read_to_string(&observed).unwrap()).exists());
            let read = |path: &str| route_log(&host, route, path);
            let log = read(&log_path);
            assert_eq!(log["exit_code"], 3);
            if mode == "partial-both" {
                assert_eq!(log["baseline"]["cached"], true);
            }
            let attempt = &log["timing"]["attempts"][0];
            let evidence = &attempt["command_evidence"];
            assert!(attempt["evidence_capture_ms"].is_u64());
            measurements.push(json!({
                "route": route, "mode": mode, "raw_bytes": reported.len(),
                "bounded_bytes": log["output"].as_str().unwrap().len(),
                "capture_ms": attempt["evidence_capture_ms"],
                "retention_ms": log["timing"]["evidence_retention_ms"],
                "status": evidence["status"],
            }));
            match mode {
                "complete" | "both" | "partial" | "redacted" | "foreign-owner" | "parent-swap"
                | "partial-ghp" | "partial-token" | "partial-key" | "partial-assignment"
                | "partial-bearer" | "partial-utf8" | "partial-both" | "secret-complete" => {
                    assert_eq!(evidence["status"], "captured", "{ctx}: {evidence}");
                    let file = &evidence["files"][0];
                    let manifest = read(file["manifests"][0]["path"].as_str().unwrap());
                    let ws = fx.repo.to_string_lossy();
                    fields!(manifest, &ctx; "task_id" => TASK_ID);
                    assert_eq!(manifest["source_workspace"], ws.as_ref(), "{ctx}");
                    let prov = &manifest["provenance"];
                    let cmd_sha = sha256_hex(cmd.as_bytes());
                    fields!(prov, &ctx; "command" => cmd.as_str(), "command_sha256" => cmd_sha);
                    fields!(prov, &ctx; "run_id" => RUN_ID, "tested_head" => fx.candidate.as_str());
                    assert_eq!(prov["role"], "candidate", "{ctx}");
                    assert_eq!(manifest["file"]["source"], "logs/runner.log");
                    let mut retained = String::new();
                    for chunk in manifest["file"]["chunks"].as_array().unwrap() {
                        let stored = read(chunk["path"].as_str().unwrap());
                        let data = stored["content"].as_str().unwrap();
                        let data_sha = sha256_hex(data.as_bytes());
                        let art_sha = sha256_hex(&serde_json::to_vec(&stored).unwrap());
                        fields!(chunk, &ctx; "offset" => retained.len(), "sha256" => data_sha);
                        assert_eq!(chunk["artifact_sha256"], art_sha, "{ctx}");
                        retained.push_str(data);
                    }
                    let partial = mode.starts_with("partial");
                    let raw_done = !partial && !matches!(mode, "redacted" | "secret-complete");
                    let (ret_n, rep_n) = (retained.len(), reported.len());
                    let (ret_h, rep_h) = (sha256_hex(retained.as_bytes()), sha256_hex(&reported));
                    fields!(file, &ctx; "retained_sha256" => ret_h, "source_sha256" => rep_h);
                    fields!(file, &ctx; "retained_bytes" => ret_n, "source_bytes" => rep_n);
                    fields!(file, &ctx; "complete" => !partial, "raw_complete" => raw_done);
                    assert_eq!(evidence["complete"], !partial);
                    if partial {
                        assert!(retained.is_empty(), "{ctx}");
                        fields!(file, &ctx; "partial_source_withheld" => true, "redacted" => true);
                    } else if matches!(mode, "redacted" | "secret-complete") {
                        lacks!(retained, &ctx; "fixture-secret-token");
                        assert_eq!(file["redacted"], true, "{ctx}");
                    } else {
                        assert_eq!(retained, raw);
                    }
                    if matches!(mode, "both" | "partial-both") {
                        let base = read(&base_path);
                        let b_ev = &base["timing"]["attempts"][0]["command_evidence"];
                        let b_man =
                            read(b_ev["files"][0]["manifests"][0]["path"].as_str().unwrap());
                        let (bp, base_sha) = (&b_man["provenance"], fx.base_sha.as_str());
                        fields!(bp, &ctx; "tested_head" => base_sha, "role" => "baseline");
                        if partial {
                            assert_eq!(b_man["file"]["retained_bytes"], 0);
                            let base_dir = fx.repo.join(".git/orbit-baseline");
                            for ent in fs::read_dir(base_dir).unwrap().flatten() {
                                if ent.path().extension().is_some_and(|ext| ext == "json") {
                                    let txt = fs::read_to_string(ent.path()).unwrap();
                                    lacks!(txt, &ctx; "ghp_Q");
                                }
                            }
                        }
                    } else if !boundary {
                        has!(log["output"].as_str().unwrap(), &ctx; "durable-detail");
                    }
                }
                "unknown-write" => {
                    fields!(evidence, &ctx; "status" => "attachment_unknown", "complete" => false);
                    let cap = &evidence["captured_files"][0];
                    fields!(cap, &ctx; "source" => "logs/runner.log", "complete" => false);
                    let paths: Vec<_> = if is_cand {
                        locked(&host.artifacts)
                            .keys()
                            .map(|key| key.1.clone())
                            .collect()
                    } else {
                        locked(&host.claim_logs).clone()
                    };
                    let ev_n = paths
                        .iter()
                        .filter(|path| path.contains("/evidence/"))
                        .count();
                    assert_eq!(ev_n, 1, "{ctx}");
                    assert!(!paths.iter().any(|path| path.ends_with(".manifest.json")));
                }
                _ => {
                    fields!(evidence, &ctx; "status" => "refused", "complete" => false);
                    assert!(evidence.get("files").is_none());
                }
            }
            if boundary {
                let bytes_list = route_retained_bytes(&host, route);
                for bytes in bytes_list {
                    lacks_all(&String::from_utf8(bytes).unwrap(), EVIDENCE_SECRETS, &ctx);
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
fn a_failing_guard_without_a_test_identity_names_the_output_tail_in_the_step_error(
    fx: &Fixture,
    host: &DeliveryHost,
) {
    let guard = "check-source-style-diff.py: crates/x/src/lib.rs STD-12 R13 line is too wide";
    let make_err = "make: *** No rule to make target 'missing-input'.  Stop.";
    let footer = "make: *** [Makefile:2: all] Error 7";
    let fail_line = "        FAIL [   0.1s] (1/1) orbit-core::runtime suite::broken";
    let phase = "ci-guardrails-phase: style wall_seconds=1 exit=2";
    let make_g = "make: *** [Makefile:9: ci-guards] Error 2";
    let make_7 = "make: *** [Makefile:9: ci-guards] Error 7";
    let wait = "make: *** Waiting for unfinished jobs....";
    let five = concat!(
        "'checking toolchain' 'checking manifests' 'checking inputs' ",
        "'checking prerequisites' 'checking build directory'",
    );
    let on = |body: String| format!("test ! -e {FEATURE} || {{ {body} }}");
    let on_err = |lines: &[&str], code: u8| {
        let echoes: String = lines
            .iter()
            .map(|ln| format!("echo \"{ln}\" >&2; "))
            .collect();
        on(format!("{echoes}exit {code};"))
    };
    let plain_end = format!("no failing test named; the output ends `checking` / `{guard}`");
    let guard_end = format!("no failing test named; the output ends `{guard}`");
    let make_end = format!("the output ends `checking prerequisites` / `{make_err}`");
    let foot_end = format!("the output ends `checking prerequisites` / `{footer}`");
    let five_end = format!(
        "the output ends `checking manifests` / `checking inputs` / \
         `checking prerequisites` / `checking build directory` / `{footer}`"
    );
    let phase_end = format!("the output ends `{phase}`");
    let c_plain = on(format!("echo 'checking' >&2; echo '{guard}' >&2; exit 2;"));
    let c_phase = on_err(&[guard, phase, make_g], 2);
    let c_wait = on_err(&[guard, make_7, wait], 7);
    let c_make = on_err(&["checking prerequisites", make_err], 2);
    let c_foot = on_err(&["checking prerequisites", footer], 7);
    let c_five = on(format!(
        "printf '%s\\n' {five} >&2; echo \"{footer}\" >&2; exit 2;"
    ));
    let c_ponly = on(format!("echo '{phase}' >&2; exit 2;"));
    let c_named = on(format!(
        "echo '{fail_line}'; echo 'trailing line'; exit 100;"
    ));
    let no: &[&str] = &[];
    let plain_req = &[plain_end.as_str(), "exit 2", "Base verdict:", "validation/"][..];
    let named_req = &[
        "failing: `orbit-core::runtime suite::broken`",
        "Base verdict:",
    ][..];
    let named_forbid = &["no failing test named", "the output ends"][..];
    let cases = rows_by_name! {
        "plain-guard" => (c_plain, plain_req, &["Required validation PATH="][..], no);
        "phase-and-make-footer" => (c_phase, &[guard_end.as_str(), "Base verdict:"][..], no,
            &["ci-guardrails-phase:", "make: ***"][..]);
        "parallel-wait-notice" => (c_wait, &[guard_end.as_str()][..], no,
            &["Waiting for unfinished jobs"][..]);
        "primary-make-error" => (c_make, &[make_end.as_str()][..], no, no);
        "silent-failed-recipe" => (c_foot, &[foot_end.as_str()][..], no, no);
        "five-line-progress" => (c_five, &[five_end.as_str()][..], no, no);
        "phase-only" => (c_ponly, &[phase_end.as_str()][..], no, no);
        "named-test-failure" => (c_named, named_req, named_forbid, no)
    };
    for (case, cmd, req, forbid, forbid_tail) in cases {
        route_err(fx, host, &cmd, |route, msg| {
            let ctx = format!("{case}/{route}");
            has_all(msg, req, &ctx);
            lacks_all(msg, forbid, &ctx);
            if !forbid_tail.is_empty() {
                let ends = msg.split("the output ends").nth(1).unwrap_or_default();
                let ends = ends.split(". Candidate log").next().unwrap_or_default();
                lacks_all(ends, forbid_tail, &ctx);
            }
        });
    }
}

/// A failing guard whose output tail quotes control-plane markers still surfaces
/// the tail in `candidate_validate` and `claim_validate` without triggering
/// control-plane classification, recovery skip, or misrouted failure handoff.
fn a_failing_guard_quoting_control_plane_markers_stays_a_candidate_failure(sandbox: &Path) {
    let out_path = sandbox.join("marker-guard-output");
    fs::write(
        &out_path,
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
    let cmd = format!(
        "test ! -e {FEATURE} || {{ cat '{}' >&2; exit 2; }}",
        out_path.display()
    );
    let (fx, host) = fx_host(sandbox);
    route_err(&fx, &host, &cmd, |route, msg| {
        has!(msg, route; "no failing test named; the output ends", "guard_tail_marker", "exit 2");
        has!(msg, route; "Base verdict:", "validation/");
        lacks!(msg, route; orbit_types::workflow::REVIEW_REPAIR_AFTER_MERGE_MARKER);
        let control = env_failure(msg)
            || baseline_red(msg)
            || is_task_blocked_by_agent(None, Some(msg))
            || orbit_types::workflow::is_upgrade_pending(None, Some(msg))
            || orbit_types::workflow::is_owner_signoff_required(None, Some(msg))
            || orbit_types::workflow::is_provider_failure(None, Some(msg))
            || orbit_types::workflow::is_pr_auto_fix_check_repair(msg);
        assert!(!control, "{route}: {msg}");
        assert_eq!(claim_code_class(msg), None, "{route}");
        assert_eq!(HeldFailure::of(None, Some(msg)), None, "{route}");
        let err = DispatchError::DeterministicActionFailed {
            action: route.into(),
            message: msg.into(),
        };
        assert_eq!(err.failure_code(), "pipeline_step_failed", "{route}: {msg}");
    });
    let val_msg = validate_err(&fx, &host);
    let input = sync_handoff(&fx, "validate", "pipeline_step_failed", &val_msg);
    let handoff = handoff_ok(&host, &input);
    assert_eq!(handoff["pr_created"], true, "{handoff}");
    let (fx, host) = fx_host_requiring(sandbox, &[&cmd]);
    let _ = run_validate_with_stub_recovery(&fx, &host);
    let recovery = host.scripted_input("test_stub_recovery");
    assert!(recovery.get("error_message").is_some());
    let (fx, host) = fx_host(sandbox);
    let shared = format!("cat '{}' >&2; exit 2", out_path.display());
    route_err(&fx, &host, &shared, |route, msg| {
        let prov_fail = orbit_types::workflow::is_provider_failure(None, Some(msg));
        let held = baseline_red(msg) && !env_failure(msg) && !prov_fail;
        assert!(held, "{route}: {msg}");
        let red = Some(ClaimFailureClass::BaselineRed);
        assert_eq!(claim_code_class(msg), red, "{route}: {msg}");
    });
    let net_cmd = concat!(
        "test ! -e src/feature.txt || { echo '[validation_environment]' >&2; ",
        "echo 'curl: (6) Could not resolve host: forge.invalid' >&2; exit 6; }",
    );
    let (fx, host) = fx_host_requiring(sandbox, &[net_cmd]);
    let net = claim_err(&host, &fx.claim_input());
    let transient = Some(ClaimFailureClass::Transient);
    assert_eq!(claim_code_class(&net), transient, "{net}");
}

fn required_validation_bounds_diagnostics_and_retains_candidate_and_base_logs(
    sandbox: &Path,
    fx: &Fixture,
    host: &DeliveryHost,
) {
    let out_path = sandbox.join("validation-output");
    let output = format!(
        "foo_bar: passing test stdout\n{}\ntest actual_failure ... FAILED\n",
        "é evidence\n".repeat(12000)
    );
    fs::write(&out_path, &output).unwrap();
    let cmd = format!(
        "test ! -e {FEATURE} || {{ cat '{}'; exit 3; }}",
        out_path.display()
    );
    route_err(fx, host, &cmd, |route, msg| {
        let (cand_path, base_path) = log_paths(route);
        assert!(msg.len() <= 16 * 1024, "{route}: {}", msg.len());
        has!(msg, route; "actual_failure", "exit 3", "failure was not reproduced");
        has!(msg, route; "Neither run declared a selection", "source causation is unconfirmed");
        has!(msg, route; &cand_path, &base_path);
        lacks!(msg, route; "candidate introduced");
        let (log, base) = failed_validation_logs(host, route);
        assert!(log["output"].as_str().unwrap().starts_with(&output));
        fields!(log, route; "failure_kind" => "candidate", "tested_head" => fx.candidate.as_str());
        fields!(base, route; "base_sha" => fx.base_sha.as_str(), "exit_code" => 0, "output" => "");
        assert_eq!(base["command"], log["command"], "{route}");
        if route == "candidate_validate" {
            has!(msg, route; &cmd, "Base verdict:");
            lacks!(msg, route; "foo_bar:");
            assert_eq!(log["baseline"]["log"], base_path);
            assert!(log["summary"].is_null() && base["summary"].is_null());
        } else {
            has!(msg, route; &fx.candidate, &fx.base_sha);
        }
    });
    let output = format!("{}\nbase failure evidence\n", "é evidence\n".repeat(12000));
    fs::write(&out_path, &output).unwrap();
    let base_cmd = format!("cat '{}'; exit 3", out_path.display());
    route_err(fx, host, &base_cmd, |route, msg| {
        let bounded = msg.len() <= 16 * 1024 && !msg.contains(&output);
        assert!(bounded && baseline_red(msg), "{route}");
        let hold = BaselineRedHold::from_text(msg).unwrap();
        assert!(hold.failures.identities[0].starts_with("diagnostic fingerprint sha256:"));
    });
    let missing = "if test -e src/feature.txt; then exit 3; else orbit-missing-base-tool; fi";
    route_err(fx, host, missing, |route, msg| {
        has!(msg, route; "could not be judged", "source causation is unconfirmed");
        lacks!(msg, route; "candidate introduced");
        assert!(!baseline_red(msg), "{route}: {msg}");
    });
}

/// Identity-less tool failures match only after generic diagnostic normalization.
fn identityless_diagnostics_hold_only_for_matching_completed_runs(
    fx: &Fixture,
    host: &DeliveryHost,
) {
    let diag = "policy denied widget";
    let deny = concat!(
        "advisories FAILED, bans ok, licenses FAILED, sources ok\\n",
        "error[vulnerability]: zip: archive extraction escapes its destination\\n",
        "    ┌─ $PWD/Cargo.lock:182:1\\n    ├ ID: RUSTSEC-2026-0368",
    );
    let cand_path = "policy denied widget\\n$PWD/src/lib.rs\\n/tmp/candidate-123/log";
    let base_path = "policy denied widget\\n$PWD/src/lib.rs\\n/tmp/base-456/log";
    let cand_noise = "PATH=/candidate/bin\\npolicy denied widget\\nfinished in 1.23s";
    let base_noise = "finished in 9.87s\\npolicy denied widget\\nPATH=/base/bin";
    let skip_msg = "policy denied widget\\nSKIP: host test unavailable";
    let def_msg = "DEFERRED: bubblewrap unavailable: denied";
    let mut fp = None;
    for (case, cand, base, exit, held) in rows_by_name! {
        "plain" => (diag, diag, 2, true);
        "ansi" => ("\\033[31mpolicy denied widget\\033[0m", diag, 2, true);
        "whitespace" => ("  policy   denied\\twidget  ", diag, 2, true);
        "paths" => (cand_path, base_path, 2, true);
        "noise" => (cand_noise, base_noise, 2, true);
        "cargo-deny" => (deny, deny, 2, true);
        "diagnostic" => ("policy denied gadget", diag, 2, false);
        "exit" => (diag, diag, 3, false);
        "empty" => ("", "", 2, false);
        "refusal" => (skip_msg, skip_msg, 2, false);
        "base-refusal" => (diag, skip_msg, 2, false);
        "deferral" => (def_msg, def_msg, 2, false)
    } {
        let cmd = format!(
            "# {case}\nif test -e {FEATURE}; then printf \"{cand}\\n\"; exit {exit}; \
             else printf \"{base}\\n\"; exit 2; fi"
        );
        route_err(fx, host, &cmd, |route, msg| {
            assert_eq!(baseline_red(msg), held, "{route} {case}: {msg}");
            if held {
                let hold = BaselineRedHold::from_text(msg).unwrap();
                assert_eq!(hold.failures.identities.len(), 1);
                let id = &hold.failures.identities[0];
                assert!(id.starts_with("diagnostic fingerprint sha256:"));
                if matches!(case, "plain" | "ansi" | "whitespace") {
                    assert_eq!(fp.get_or_insert_with(|| id.clone()), id);
                }
            }
        });
    }
}

/// A missing validation tool is refused with the full searched PATH, both in the action error and the durable command log [ORB-13963], even when the resolved PATH differs from the launcher or exceeds 1024 bytes.
fn missing_required_validation_tool_reports_its_search_path(sandbox: &Path) {
    let fx = Fixture::new(sandbox);
    let launcher_path = std::env::var("PATH").unwrap();
    let long_path = format!("{MINIMAL_PATH}{}", ":/orbit-missing-é".repeat(100));
    for resolved in [None, Some(MINIMAL_PATH), Some(long_path.as_str())] {
        let host = host_in_progress(&fx);
        if let Some(path) = resolved {
            let env = vec![("PATH".into(), path.into())];
            host.resolve_validation_env(ValidationEnvironment::launcher(env));
        }
        host.require_commands(&["orbit_missing_validation_tool_13963"]);
        let searched = resolved.unwrap_or(&launcher_path);
        let diag = format!("Required validation PATH={searched}");
        has!(validate_err(&fx, &host), "search-path"; &diag);
        let log = log0(&host);
        assert_eq!(log["exit_code"], 127);
        assert_eq!(log["validation_env"]["path"], searched);
        has!(log["output"].as_str().unwrap(), "search-path"; &diag);
    }
}

/// A drain launched from a minimal PATH still validates with the owner's login-shell toolchain, and the log records that the login shell decided PATH [ORB-13987].
fn validation_from_a_minimal_launcher_path_uses_the_login_shell_toolchain(sandbox: &Path) {
    let (fx, host) = fx_host_requiring(sandbox, &[PROFILE_TOOL]);
    let (launcher, shell, tools) = login_shell_toolchain(sandbox);
    host.resolve_validation_env(ValidationEnvironment::resolve(
        &orbit_common::Env::capture(),
        launcher,
        &ValidationEnvPolicy::default(),
        &LoginShell::new(shell, Duration::from_secs(10)),
    ));
    let validated = validate_ok(&fx, &host);
    assert_eq!(validated["decision"], "passed");
    let venv = &validated["validation_env"];
    fields!(venv, "login"; "source" => "login_shell", "probe_mode" => "interactive_login");
    assert!(venv["fallback_reason"].is_null());
    let log = log0(&host);
    fields!(log, "login-log"; "output" => "lint-ok", "failure_kind" => Value::Null);
    assert_eq!(log["validation_env"]["source"], "login_shell");
    let path = log["validation_env"]["path"].as_str().unwrap();
    assert!(path.starts_with(&format!("{}:", tools.display())) && path.ends_with(MINIMAL_PATH));
}

fn a_missing_validation_tool_is_an_environment_failure(sandbox: &Path) {
    let (fx, host) = fx_host_requiring(sandbox, &[PROFILE_TOOL]);
    let (launcher, _, _) = login_shell_toolchain(sandbox);
    host.resolve_validation_env(ValidationEnvironment::launcher(launcher));
    let remote_before = fx.remote_tip(BRANCH);
    let msg = validate_err(&fx, &host);
    assert!(env_failure(&msg), "{msg}");
    let tool = format!("`{PROFILE_TOOL}`");
    let path = format!("PATH={MINIMAL_PATH}");
    has!(msg, "missing-tool"; &tool, &path, "source: launcher_fallback");
    let log = log0(&host);
    fields!(log, "missing"; "exit_code" => 127, "failure_kind" => "environment");
    assert_eq!(log["missing_tool"], PROFILE_TOOL);
    assert_eq!(log["validation_env"]["source"], "launcher_fallback");
    status_is(&host, TaskStatus::InProgress, "missing-tool");
    let handoff = failure_handoff_ok(&fx, &host, "validate", "validation_environment", &msg);
    fields!(handoff, "missing"; "decision" => "blocked_validation_environment");
    assert_eq!(handoff["head_sha"], fx.candidate);
    assert_held_without_pr(&fx, &handoff, &remote_before, "missing tool");
    assert_eq!(fx.durable_candidate(&handoff), fx.candidate);
    assert_eq!(fx.head(), fx.candidate);
    status_is(&host, TaskStatus::Blocked, "missing-tool");
    let comment = last_comment(&host);
    assert_failure_comment(&comment);
    assert!(comment.contains("missing"));
}

/// The owner validates outside any agent sandbox, so a required command that exits zero after printing a `DEFERRED:` notice never ran its sandbox-confined path before delivery [ORB-15287].
fn a_required_pass_that_deferred_a_sandbox_path_is_an_environment_failure(
    fx: &Fixture,
    host: &DeliveryHost,
) {
    let refused = "bwrap: No permissions to create new namespace";
    let notice = orbit_exec::bwrap_deferral_notice("sandboxed_path", refused);
    let remote_before = fx.remote_tip(BRANCH);
    host.require_commands(&[&format!("echo '{notice}' >&2")]);
    let msg = validate_err(fx, host);
    assert!(env_failure(&msg), "{msg}");
    has!(msg, "deferred-pass"; &notice, &fx.candidate);
    let log = log0(host);
    fields!(log, "deferred"; "exit_code" => 0, "failure_kind" => "environment");
    assert_eq!(log["deferred_notice"], notice);
    assert_eq!(fx.remote_tip(BRANCH), remote_before, "nothing was pushed");
    host.ship_pr();
    let input = fx.claim_input();
    assert_claim_env_notice(host, &input, &notice);
    host.require_commands(&[&format!("echo '{notice}' >&2; test ! -e {FEATURE}")]);
    let failed = validate_err(fx, host);
    assert!(!env_failure(&failed), "{failed}");
    has!(failed, "failed-with-notice"; "failure was not reproduced");
    lacks!(failed, "failed-with-notice"; "candidate introduced");
    assert_eq!(log0(host)["failure_kind"], "candidate");
    host.require_commands(&[&format!("echo 'saw {notice}'")]);
    assert_eq!(validate_ok(fx, host)["decision"], "passed");
    let cfg_note = orbit_common::test_env::git_feature_deferral_notice(
        "git version 2.43.0",
        "proc_spawn_lockdown::direct_git_config_and_remote_reads_remain_available",
        "config get",
        "exit status and output of config get",
    );
    let fsck_note = orbit_common::test_env::git_feature_deferral_notice(
        "git version 2.43.0",
        concat!(
            "app::task::pilot::source::tests::source::",
            "legacy_dotfile_keep_is_replaced_with_directory_and_passes_ref_checks",
        ),
        "fsck ref-name checks",
        "the legacy dotfile fsck assertion",
    );
    let git_cmd = format!("printf '%s\\n%s\\n' '{cfg_note}' '{fsck_note}' >&2");
    host.require_commands(&[&git_cmd]);
    assert_eq!(validate_ok(fx, host)["decision"], "passed");
    let log = log0(host);
    let none = Value::Null;
    fields!(log, "git-note"; "deferred_notice" => none, "host_output_refusal" => none);
    assert_eq!(claim_ok(host, &input)["commands"], json!([git_cmd]));
    host.require_commands(&[&format!("echo '{cfg_note}' >&2; test ! -e {FEATURE}")]);
    let _ = validate_err(fx, host);
    let log = log0(host);
    fields!(log, "git-fail"; "deferred_notice" => none, "host_output_refusal" => none);
}

// Deferred sandbox handoff [ORB-15287]
/// An implementer whose affected-test gate passed with only Bubblewrap deferrals hands the gate off instead of failing [ORB-15287].
fn a_documented_bubblewrap_deferral_is_accepted_and_replayed_before_delivery(
    fx: &Fixture,
    host: &DeliveryHost,
    gate: &Gate,
) {
    let record = deferral(fx, &gate.command());
    run_implementation(fx, host, Some(deferral_handoff(fx, &record))).unwrap();
    let kept = deferred_log(host);
    fields!(kept, "bwrap-kept"; "run_id" => RUN_ID, "deferred" => record.clone());
    assert_commit_deferred(host, &record);
    let probed = vec![(BUBBLEWRAP_NAMESPACE_PROBE.into(), None, fx.repo.clone())];
    assert_eq!(host.probes(), probed);
    assert_eq!(gate.runs(), 1, "the owner ran the deferred gate itself");
    let replay = host.run_log("1.json");
    fields!(replay, "bwrap"; "command" => gate.command(), "deferred_sandbox_replay" => true);
    assert_eq!(replay["exit_code"], 0);
    assert_eq!(replay["summary"]["tests_run"], 3);
    run_implementation(fx, host, None).unwrap();
    assert_eq!(gate.runs(), 2);
    gate.defers();
    let held = run_implementation(fx, host, None).unwrap_err();
    assert!(env_failure(&held) && held.contains("deferred a sandbox-confined path"));
    gate.executes_nothing();
    has!(run_implementation(fx, host, None).unwrap_err(), "empty-replay"; "replayed nothing");
    gate.fails();
    let red = run_implementation(fx, host, None).unwrap_err();
    assert!(baseline_red(&red), "{red}");
    let hold = BaselineRedHold::from_text(&red).unwrap();
    assert!(hold.failures.identities[0].starts_with("diagnostic fingerprint sha256:"));
    gate.executes();
    let runs = gate.runs();
    run_implementation(fx, host, Some(json!({"summary": "done"}))).unwrap();
    assert_eq!(gate.runs(), runs, "nothing is left to replay");
    assert_eq!(deferred_log(host)["deferred"], Value::Null);
}

/// Every handoff whose derivation is not the sanctioned case, only notices of sandboxes whose probe the lane refuses (Bubblewrap [ORB-15287], Seatbelt [ORB-15409], or both [ORB-15692]), fails the implement step before commit: nothing is validated, replayed or kept, and the failure names what is wrong [ORB-15516].
fn a_deferral_that_is_not_the_sanctioned_case_fails_the_implement_step(sandbox: &Path) {
    let (fx, gate) = (Fixture::new(sandbox), Gate::new(sandbox));
    let valid = deferral(&fx, &gate.command());
    let sb = seatbelt_deferral(&fx, &gate.command());
    let with_field = |base: &Value, field: &str, value: Value| {
        let mut rec = base.clone();
        rec[field] = value;
        rec
    };
    let with = |field: &str, value: Value| with_field(&valid, field, value);
    let sb_with = |field: &str, value: Value| with_field(&sb, field, value);
    let both_bwrap = |line: &str| with("notices", json!([bwrap_notice(), line]));
    let both_sb = |line: &str| sb_with("notices", json!([seatbelt_notice(), line]));
    let bp = |code: i32, out: &str| Some(probe(BUBBLEWRAP_NAMESPACE_PROBE, code.into(), out));
    let sp = |code: i32, out: &str| Some(probe(SEATBELT_APPLY_PROBE, code.into(), out));
    let not_s = "is not a Bubblewrap, Seatbelt or ps-denied deferral";
    let no_sb = "no refused Seatbelt apply probe";
    let no_ns = "no failing namespace probe";
    let no_gate = "not one of the owner's validation gates";
    let sb_err = "sandbox-exec: sandbox_apply: Operation not permitted";
    let bwrap_err = "bwrap: No permissions to create new namespace";
    let landlock = json!(["DEFERRED: landlock unavailable: confined_child: unsupported"]);
    let sb_skip = json!(["SKIP: seatbelt_child: sandbox_apply: Operation not permitted"]);
    let ps_skip = "SKIP: the sandbox denied running ps: Operation not permitted (os error 1)";
    let uid_map = "bwrap: setting up uid map: Permission denied";
    let bad_prb = probe(BUBBLEWRAP_NAMESPACE_PROBE, 1, uid_map);
    let no_kern = "the probe could not run: No such file or directory";
    let macos_only = "only a claimed leaf on macOS may defer";
    let refuse = |case: &str, def: Value, ans: &Value, prb: Option<Value>, reason: &str| {
        let host = host_in_progress(&fx);
        host.gate_commands(&gate);
        if let Some(val) = prb {
            let key = ans.as_str().unwrap().into();
            locked(&host.deferral_answers).insert(key, serde_json::from_value(val).unwrap());
        }
        let body = json!({"summary": "done", "deferred_sandbox_validation": def});
        let refusal = run_implementation(&fx, &host, Some(body)).expect_err(case);
        has!(refusal, case; "`deferred_sandbox_validation`", reason);
        has!(refusal, case; "DEFERRED: agent lane sandbox cannot nest Bubblewrap:");
        has!(refusal, case; "the Linux owner runs natively as host sandbox tests");
        let attached = |path: &str| host.has_artifact(TASK_ID, path);
        let run_log = format!("validation/{RUN_ID}/0.json");
        assert!(
            !attached(&run_log) && !attached(DEFERRED_SANDBOX_ARTIFACT),
            "{case}"
        );
    };
    let check = |case: &str, rec: Value, prb: Option<Value>, extra: Option<Value>, rsn: &str| {
        let mut handoff = handoff_for(&fx, &rec);
        if let Some(map) = extra.and_then(|val| val.as_object().cloned()) {
            handoff.as_object_mut().unwrap().extend(map);
        }
        refuse(case, handoff, &rec["probe"]["command"], prb, rsn);
    };
    let ps_arr = json!([ps_notice()]);
    let codeql = json!("scripts/codeql-rust-local.sh");
    let mcp = json!("cargo test -p orbit-cli --test mcp");
    for (case, rec, reason) in rows_by_name! {
        "a SKIP line" => (both_bwrap("SKIP: shell_child: sandbox unavailable"), not_s);
        "a notice of neither sandbox" => (with("notices", landlock), not_s);
        "a Seatbelt denial that is not the guard's notice" => (sb_with("notices", sb_skip), not_s);
        "a non-Seatbelt skip beside a Seatbelt notice" => (both_sb(ps_skip), not_s);
        "a ps-denied notice in an owner run" => (with("notices", ps_arr), macos_only);
        "a Seatbelt gate that failed" => (sb_with("exit_code", json!(1)), "exited 1");
        "no notice" => (with("notices", json!([])), "lists no deferral notice");
        "zero tests" => (with("tests_run", json!(0)), "executed no tests");
        "the wrong base" => (with("base", json!(fx.candidate)), "not the pinned delivery base");
        "a nonzero exit" => (with("exit_code", json!(101)), "exited 101");
        "a command no host replays" => (with("command", codeql), no_gate);
        "a host-required criterion" => (with("command", mcp), no_gate);
        "a gate that records no command" =>
            (with("command", Value::Null), "names no gate `command`")
    } {
        check(case, rec, None, None, reason);
    }
    let mixed_sb = sb_with("notices", json!([bwrap_notice(), seatbelt_notice()]));
    let mixed_bw = with("notices", json!([seatbelt_notice(), bwrap_notice()]));
    let bw_probe = Some(valid["probe"].clone());
    for (case, rec, prb, reason) in rows_by_name! {
        "a Seatbelt notice beside a Bubblewrap one, in a lane that applies Seatbelt" =>
            (mixed_sb, sp(0, ""), no_sb);
        "a Bubblewrap notice beside a Seatbelt one, in a lane that creates namespaces" =>
            (mixed_bw, bp(0, ""), no_ns);
        "a lane that answers the Seatbelt probe with the namespace one" =>
            (sb.clone(), bw_probe, "names the probe");
        "a lane that applies Seatbelt" => (sb.clone(), sp(0, ""), no_sb);
        "a Seatbelt probe that failed otherwise" => (sb.clone(), sp(1, sb_err), no_sb);
        "a Seatbelt probe carrying the namespace refusal" => (sb.clone(), sp(71, bwrap_err), no_sb);
        "a lane that creates namespaces" => (valid.clone(), bp(0, ""), no_ns);
        "a probe that never reached the kernel" => (valid.clone(), bp(-1, no_kern), no_ns)
    } {
        check(case, rec, prb, None, reason);
    }
    for (case, rec, extra, reason) in rows_by_name! {
        "a Seatbelt handoff that claims a pass" =>
            (sb.clone(), json!({"passed": true}), "unknown field `passed`");
        "a hand-written probe that is not Orbit's" =>
            (valid.clone(), json!({"probe": bad_prb}), "hands `probe` as");
        "a hand-written count that is not the summary's" =>
            (valid.clone(), json!({"tests_run": 1}), "hands `tests_run` as 1");
        "a handoff that claims a coverage" =>
            (valid.clone(), json!({"coverage": "not_run"}), "unknown field `coverage`")
    } {
        check(case, rec, None, Some(extra), reason);
    }
    let repo_name = fx.repo.file_name().unwrap().to_string_lossy();
    let escape = format!(".orbit/tmp/../../../{repo_name}");
    let not_tmp = "is not a file in the checkout's `.orbit/tmp`";
    for (case, payload, reason) in rows_by_name! {
        "a hand-written record that names no summary" => (valid, "names no gate summary");
        "a summary outside the scratch directory" => (json!({"summary": FEATURE}), not_tmp);
        "a summary that escapes the checkout" => (json!({"summary": escape}), not_tmp)
    } {
        refuse(case, payload, &Value::Null, None, reason);
    }
    assert_eq!(gate.runs(), 0, "no refused handoff reaches a replay");
}

/// A claimed leaf always runs its implementer, so its validation replays the gate from this attempt's output before publication, and the pin expects the replay among the results [ORB-15287].
fn a_claimed_leaf_replays_its_implementers_deferral_before_publication(
    fx: &Fixture,
    host: &DeliveryHost,
    gate: &Gate,
) {
    host.ship_pr();
    let mut input = claim_deferral_input(fx, deferral(fx, &gate.command()));
    let pending = claim_replay_pinned(host, &mut input, gate, "claimed leaf");
    assert_eq!(pending["commands"], json!(["true", gate.command()]));
    gate.defers();
    assert!(env_failure(&claim_err(host, &input)));
    input["implementation"]["deferred_sandbox_validation"]["command"] = json!("make goldens");
    let err = claim_err(host, &input);
    has!(err, "unknown-gate"; "not one of this host's validation gates");
    has!(err, "unknown-gate"; "from this host's configuration");
}

/// A macOS implementer whose gate passed with only the Seatbelt guard's skips hands it off like a Bubblewrap deferral [ORB-15409].
fn a_documented_seatbelt_deferral_is_accepted_and_replayed_before_publication(
    fx: &Fixture,
    host: &DeliveryHost,
    gate: &Gate,
) {
    let record = seatbelt_deferral(fx, &gate.command());
    run_implementation(fx, host, Some(deferral_handoff(fx, &record))).unwrap();
    assert_eq!(deferred_log(host)["deferred"], record);
    fields!(host.run_log("1.json"), "sb"; "deferred_sandbox_replay" => true, "exit_code" => 0);
    assert_eq!(gate.runs(), 1);
    host.ship_pr();
    let mut input = claim_deferral_input(fx, record);
    claim_replay_pinned(host, &mut input, gate, "seatbelt");
    gate.skips_seatbelt();
    assert_claim_env_notice(host, &input, &seatbelt_notice());
    gate.fails();
    assert!(claim_err(host, &input).contains(&gate.command()));
}

/// A macOS claimed leaf whose agent sandbox refuses to exec `ps` hands off the tests that compare against it like a nested-Seatbelt skip [ORB-15587].
fn a_macos_claimed_leafs_ps_denied_deferral_is_replayed_before_publication(
    fx: &Fixture,
    host: &DeliveryHost,
    gate: &Gate,
) {
    host.ship_pr();
    host.set_os(EvidenceHostOs::Macos);
    let record = ps_deferral(fx, &gate.command());
    run_claimed_implementation(fx, host, deferral_handoff(fx, &record)).unwrap();
    assert_commit_deferred(host, &record);
    let first = host.probes().first().map(|prb| prb.0.clone());
    assert_eq!(first.as_deref(), Some(PS_EXEC_PROBE));
    assert!(!host.has_artifact(TASK_ID, DEFERRED_SANDBOX_ARTIFACT) && gate.runs() == 1);
    gate.fails();
    let failed = run_claimed_implementation(fx, host, deferral_handoff(fx, &record)).unwrap_err();
    assert!(failed.contains(&gate.command()) && !env_failure(&failed));
    gate.denies_ps();
    let held = run_claimed_implementation(fx, host, deferral_handoff(fx, &record)).unwrap_err();
    assert!(env_failure(&held) && held.contains(&ps_notice()));
    gate.executes();
    host.set_os(EvidenceHostOs::Linux);
    let runs = gate.runs();
    let refused = run_claimed_implementation(fx, host, deferral_handoff(fx, &record)).unwrap_err();
    has!(refused, "linux-ps"; "`deferred_sandbox_validation`");
    has!(refused, "linux-ps"; "only a claimed leaf on macOS may defer");
    assert_eq!(gate.runs(), runs, "a refused handoff reaches no replay");
}

/// A macOS claimed leaf's broad gate prints Seatbelt skips and ps-denied deferrals together, and one record defers both once Orbit's probe of each refuses in the lane [ORB-15692].
fn a_seatbelt_and_ps_denied_deferral_is_replayed_like_a_single_sandboxs(
    fx: &Fixture,
    host: &DeliveryHost,
    gate: &Gate,
) {
    host.ship_pr();
    host.set_os(EvidenceHostOs::Macos);
    let record = mixed_deferral(fx, &gate.command());
    run_claimed_implementation(fx, host, deferral_handoff(fx, &record)).unwrap();
    assert_commit_deferred(host, &record);
    let probes: Vec<_> = host.probes().iter().map(|prb| prb.0.clone()).collect();
    assert_eq!(probes, [SEATBELT_APPLY_PROBE, PS_EXEC_PROBE]);
    assert_eq!(gate.runs(), 1, "the claim host replayed the gate once");
    let mut input = claim_deferral_input(fx, record);
    claim_replay_pinned(host, &mut input, gate, "mixed");
    let checks = [
        (Gate::skips_seatbelt as fn(&Gate), seatbelt_notice()),
        (Gate::denies_ps, ps_notice()),
    ];
    for (still, notice) in checks {
        still(gate);
        assert_claim_env_notice(host, &input, &notice);
    }
    let owner = host_in_progress(fx);
    owner.gate_commands(gate);
    attach_deferred(&owner, &mixed_deferral(fx, &gate.command()));
    gate.executes();
    let runs = gate.runs();
    run_implementation(fx, &owner, None).unwrap();
    assert_eq!(gate.runs(), runs + 1);
    gate.skips_seatbelt();
    assert!(env_failure(
        &run_implementation(fx, &owner, None).unwrap_err()
    ));
}

fn an_implementer_blocker_keeps_the_dirty_candidate_without_a_pr(
    fx: &Fixture,
    host: &DeliveryHost,
) {
    let (head_before, remote_before) = (fx.head(), fx.remote_tip(BRANCH));
    fx.write_repo("src/wip.txt", "still drafting\n");
    let blocker = AgentBlocker {
        kind: "environment".into(),
        evidence: "the toolchain the task needs is not installed".into(),
        requires_os: None,
    };
    let msg = task_blocked_by_agent_message(&blocker);
    let handoff = failure_handoff_ok(fx, host, "implement_bundle", "task_blocked_by_agent", &msg);
    let ws = fx.repo.to_string_lossy();
    fields!(handoff, "blocker"; "decision" => "blocked_by_agent", "worktree" => ws.as_ref());
    fields!(handoff, "blocker"; "blocker_kind" => "environment");
    assert_eq!(handoff["head_sha"], head_before);
    assert!(handoff["recovery"].as_str().unwrap().contains("patch"));
    assert_held_without_pr(fx, &handoff, &remote_before, "blocker");
    assert_eq!(fx.head(), head_before, "the dirty tree is not committed");
    assert_file(fx, "src/wip.txt", "still drafting\n", "blocker");
    status_is(host, TaskStatus::Blocked, "blocker");
    let (event, note, decision) = last_status_event(host);
    assert_eq!(event.as_deref(), Some("task_blocked_by_agent"));
    assert_eq!(decision, Some(TaskDecision::AgentBlocked { blocker }));
    let note = note.unwrap();
    assert!(note.contains("kind=environment") && is_task_blocked_by_agent(None, Some(&note)));
    let run = handoff["handoff_run_id"].as_str().unwrap();
    let branch = handoff["branch"].as_str().unwrap();
    let expected = format!(
        "[task_blocked_by_agent] kind=environment an agent declared a blocker: run={run}, \
         failed_step=implement_bundle, candidate={head_before}, branch={branch}; no PR was opened"
    );
    assert_eq!(note, expected);
    has!(assert_last_failure_comment(host), "blocker"; "blocker");
}

fn an_unresolved_adoption_conflict_is_kept_out_of_the_open_pull_request(sandbox: &Path) {
    let (fx, host) = fx_host(sandbox);
    host.publish_pr(TASK_ID);
    let published = host.task(TASK_ID).external_refs;
    let (head_before, remote_before) = (fx.head(), fx.remote_tip(BRANCH));
    fx.write_repo("README.md", ADOPTION_CONFLICT);
    let input = adopted_conflict_input(&fx, "implement_one", &["README.md"]);
    let handoff = handoff_ok(&host, &input);
    let ws = fx.repo.to_string_lossy();
    fields!(handoff, "conflict"; "decision" => "blocked_adoption_conflict", "published" => false);
    fields!(handoff, "conflict"; "conflicting_paths" => json!(["README.md"]));
    assert_eq!(handoff["worktree"], ws.as_ref());
    assert_eq!(handoff["pull_request"], PR_NUMBER);
    assert_held_without_pr(&fx, &handoff, &remote_before, "adoption conflict");
    assert_eq!(fx.head(), head_before, "conflict bytes stay uncommitted");
    assert_file(&fx, "README.md", ADOPTION_CONFLICT, "adoption");
    assert_eq!(host.task(TASK_ID).external_refs, published);
    status_is(&host, TaskStatus::Blocked, "adoption");
    let (event, note, _) = last_status_event(&host);
    assert_eq!(event.as_deref(), Some("pr_failure_handoff"));
    let note = note.unwrap();
    let names_pr = note.contains(&format!("#{PR_NUMBER}"));
    assert!(note.ends_with("conflicts=README.md") && names_pr, "{note}");
    let art = format!("adoption-conflict-{RUN_ID}.patch");
    assert!(handoff["retained_patch"].as_str().unwrap().contains(&art));
    let bytes = locked(&host.artifacts)[&(TASK_ID.into(), art)].clone();
    let saved = String::from_utf8(bytes).unwrap();
    assert!(saved.contains("<<<<<<< HEAD"), "{saved}");
    has!(last_comment(&host), "adoption"; "`README.md`", "nothing was committed");
    let (fx, host) = fx_host(sandbox);
    fx.write_repo("README.md", format!("edited\n{ADOPTION_CONFLICT}"));
    let partial = handoff_ok(&host, &adopted_readme_conflict(&fx));
    let decision = &partial["decision"];
    assert_eq!(decision, "blocked_adoption_conflict", "{partial}");
}

fn a_resolved_or_reviewed_adoption_conflict_still_publishes_normally(sandbox: &Path) {
    let (fx, host) = fx_host(sandbox);
    let remote_before = fx.remote_tip(BRANCH);
    fx.write_repo("README.md", "resolved\n");
    let handoff = handoff_ok(&host, &adopted_readme_conflict(&fx));
    fields!(handoff, "resolved"; "decision" => "blocked_failure_pr", "pr_created" => true);
    assert_ne!(fx.remote_tip(BRANCH), remote_before);
    let (fx, host) = fx_host(sandbox);
    fx.commit("README.md", ADOPTION_CONFLICT);
    fx.write_repo(
        "README.md",
        format!("{ADOPTION_CONFLICT}reviewed addition\n"),
    );
    let handoff = handoff_ok(&host, &adopted_readme_conflict(&fx));
    fields!(handoff, "reviewed"; "decision" => "blocked_failure_pr", "pr_created" => true);
    let shown = fx.git(&["show", &format!("{BRANCH}:README.md")]);
    assert_eq!(shown, format!("{ADOPTION_CONFLICT}reviewed addition"));
}

/// Unjudged dirty candidates are committed to a durable ref without publishing
/// a PR or changing task status. Classification remains specific to each row.
fn implementation_handoff_contracts(sandbox: &Path) {
    run_rows(
        sandbox,
        &scenario_rows![
            @fx an_implementer_blocker_keeps_the_dirty_candidate_without_a_pr,
            an_unresolved_adoption_conflict_is_kept_out_of_the_open_pull_request,
            a_resolved_or_reviewed_adoption_conflict_still_publishes_normally,
        ],
    );
    let prov = Some(("provider_failure", "provider_refusal"));
    let upg = Some(("blocker_kind", "orbit.generation_switch_pending"));
    let rows = rows_by_name! {
        "a_provider_failure_commits_the_candidate_without_a_pr_or_a_status_write" =>
            ("implement_one", "provider_refusal", "half written\n", "held_provider_failure", prov);
        "an_upgrade_refused_reviewer_holds_the_candidate_without_blocking_the_task" =>
            ("review", "upgrade_pending", "reviewer fix in progress\n",
                "held_upgrade_pending", upg);
        "a_child_its_parent_stopped_waiting_for_holds_its_candidate" =>
            ("validate", "child_timeout", "implementation under validation\n",
                "held_child_timeout", None);
        "an_owner_signoff_hold_commits_the_candidate_without_a_pr_or_a_status_write" =>
            ("implement_one", "owner_signoff_required", "validated candidate\n",
                "held_owner_signoff", None)
    };
    for (name, step, code, contents, decision, detail) in rows {
        run_named_row(sandbox, name, |row| {
            let msg = held_failure_message(code);
            let (fx, host) = fx_host(row);
            let (head_before, remote_before) = (fx.head(), fx.remote_tip(BRANCH));
            fx.write_repo("src/wip.txt", contents);
            let handoff = failure_handoff_ok(&fx, &host, step, code, &msg);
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
                assert!(handoff["task_spec_digest"].is_string(), "{name}: {handoff}");
                let head = fx.head();
                let needles = [
                    "Owner sign-off",
                    head.as_str(),
                    BRANCH,
                    "approval is recorded",
                ];
                let signed = has_comment(&host, &needles);
                assert!(signed, "{name}: missing owner sign-off comment");
                let held = history_events(&host, orbit_types::workflow::CANDIDATE_HELD_EVENT);
                let noted = |nt: &str| nt.contains(&head) && nt.contains(BRANCH);
                let has_hist = held
                    .iter()
                    .any(|ent| ent.note.as_deref().is_some_and(noted));
                assert!(has_hist, "{name}: history records the held candidate");
            }
        });
    }
}

/// Normal child output cannot impersonate a supervisor stop [ORB-15507]. The synchronized base prints the same note but passes the command.
fn printed_supervisor_notes_remain_candidate_failures_on_both_streams(
    fx: &Fixture,
    host: &DeliveryHost,
) {
    let notes = [
        "process output capture limit exceeded on stderr",
        "process interrupted by signal SIGTERM",
        "process terminated with signal: 9 (SIGKILL)",
    ];
    for note in notes {
        for redirect in ["", " >&2"] {
            let cmd = format!(
                "printf '%s\\n' '{note}'{redirect}; \
                 if test -f {FEATURE}; then exit 1; else exit 0; fi"
            );
            route_err(fx, host, &cmd, |route, msg| {
                let ctx = format!("{route}: {cmd}");
                let env = msg.contains("[validation_environment]");
                assert!(!env && !baseline_red(msg), "{ctx}");
                let (log, base) = failed_validation_logs(host, route);
                fields!(log, &ctx; "exit_code" => 1, "timed_out" => false);
                assert_eq!(log["failure_kind"], "candidate", "{ctx}");
                assert_eq!(log["baseline"]["decision"], "passed", "{ctx}: {log}");
                if route == "candidate_validate" {
                    fields!(base, &ctx; "exit_code" => 0, "base_sha" => fx.base_sha.as_str());
                }
            });
        }
    }
    assert_eq!(fx.head(), fx.candidate);
}

fn supervisor_stops_are_environment_failures_and_never_poison_the_base_cache(sandbox: &Path) {
    extern "C" fn retain_fixture_process(_signal: libc::c_int) {}
    let handler = retain_fixture_process as *const () as libc::sighandler_t;
    assert_ne!(
        unsafe { libc::signal(libc::SIGTERM, handler) },
        libc::SIG_ERR
    );
    // Keep the initial diagnostic and force a supervisor stop when stderr
    // exceeds this ceiling. The supervisor reads the host's execution settings.
    let execution = ExecutionSettings::resolve(&Env::from_vars(
        std::env::vars_os().chain([(ORBIT_EXEC_OUTPUT_CAPTURE_LIMIT_BYTES.into(), "4096".into())]),
    ));
    let first_fail = "spawn /tmp/orbit-build/debug/orbit: No such file or directory";
    let cap_stop = concat!(
        "printf '%s\\n' \"thread 'spawns_orbit' (7) panicked at tests/cli.rs:4:29:\" ",
        "'spawn /tmp/orbit-build/debug/orbit: No such file or directory (os error 2)' >&2\n",
        "printf '%8192s' '' >&2",
    );
    let stops = rows_by_name! {
        cap_stop => ("process output capture limit exceeded on stderr");
        "kill -KILL $$" => ("process terminated with");
        "kill -TERM $PPID; sleep 60" => ("process interrupted by signal SIGTERM")
    };
    for (idx, (stop, cause)) in stops.into_iter().enumerate() {
        for base_only in [false, true] {
            let root = sandbox.join(format!("stop-{idx}-{base_only}"));
            fs::create_dir_all(&root).unwrap();
            let runs = root.join("runs");
            let mut fx = Fixture::new(&root);
            let base_sh = format!("#!/bin/sh\necho ran >> '{}'\n{stop}\n", runs.display());
            fx.commit_on_base("stop.sh", &base_sh);
            fx.rebase_candidate();
            let cand = if base_only {
                let cand_sh = format!("#!/bin/sh\necho ran >> '{}'\nexit 137\n", runs.display());
                fx.commit("stop.sh", &cand_sh)
            } else {
                fx.candidate.clone()
            };
            let mut host = host_in_progress(&fx);
            host.execution = Some(execution.clone());
            host.require_commands(&["exec sh stop.sh"]);
            for attempt in 1..=2 {
                let msg = validate_err(&fx, &host);
                has!(msg, cause; "[validation_environment]", cause);
                assert_eq!(msg.contains(first_fail), idx == 0 && !base_only);
                assert!(!baseline_red(&msg), "{msg}");
                let log = log0(&host);
                assert_eq!(log["failure_kind"], "environment", "{log}");
                if base_only {
                    let base = &log["baseline"];
                    fields!(base, cause; "decision" => "inconclusive", "cached" => false);
                } else {
                    assert!(log["baseline"].is_null());
                }
                assert_eq!(line_count(&runs), attempt * if base_only { 2 } else { 1 });
            }
            assert_eq!(fx.head(), cand, "validation preserves the candidate");
        }
    }
}

fn a_required_command_red_on_the_base_holds_the_task_without_a_pr(sandbox: &Path) {
    let runs = sandbox.join("lint-runs");
    let (fx, host) = fx_red_lint(sandbox, &runs);
    let remote_before = fx.remote_tip(BRANCH);
    let mut input = fx.validate_input();
    input["base_ref"] = json!(BASE);
    let results = std::thread::scope(|scope| {
        let first = scope.spawn(|| action(&host, "candidate_validate", &input));
        let second = scope.spawn(|| action(&host, "candidate_validate", &input));
        [first.join().unwrap(), second.join().unwrap()]
    });
    let msgs = results.map(|res| res.unwrap_err().to_string());
    assert!(msgs.iter().all(|msg| baseline_red(msg)));
    assert_eq!(line_count(&runs), 3);
    let hold = BaselineRedHold::from_text(&msgs[0]).unwrap();
    let lint = ["README.md:1:1: error: lint is red"];
    assert_eq!(hold.failures.identities, lint);
    let path_line = |ln: &String| ln.starts_with("Required validation PATH=");
    assert!(!hold.failures.tail.iter().any(path_line));
    has!(msgs[0], "red-base"; "failing:", "lint is red");
    assert_eq!(hold.base_ref, BASE);
    assert_eq!(hold.base_sha, fx.base_sha);
    assert_eq!(hold.command, RED_LINT);
    assert_eq!(hold.run_id, RUN_ID);
    assert_eq!(hold.selection, None);
    let log = log0(&host);
    fields!(log, "red-log"; "exit_code" => 2, "failure_kind" => "baseline_red");
    fields!(log["baseline"], "red-base"; "decision" => "failed", "exit_code" => 2);
    let base_log = host.run_log("0.baseline.json");
    fields!(base_log, "base-log"; "base_sha" => fx.base_sha.as_str(), "passed" => false);
    let base_out = base_log["output"].as_str().unwrap_or_default();
    assert!(base_out.contains("error: lint is red"));
    let handoff = failure_handoff_ok(&fx, &host, "validate", "baseline_red", &msgs[0]);
    assert_eq!(handoff["decision"], "held_baseline_red");
    assert_held_without_pr(&fx, &handoff, &remote_before, "baseline-red");
    assert_eq!(fx.head(), fx.candidate, "the candidate is kept");
    status_is(&host, TaskStatus::Backlog, "red-base");
    assert_baseline_hold_recorded(&host, &hold);
    match baseline_hold_status(&host, &fx.repo, &hold) {
        BaselineHoldStatus::Holding(reason) => assert!(reason.contains("lint is red"), "{reason}"),
        lifted => panic!("the base ref still points at the red commit: {lifted:?}"),
    }
    assert_baseline_hold_lifts_on_clean_base(&fx, &host, &hold);
}

/// [ORB-15375] A candidate whose failing tests all fail on a red base — the same tests, or some of them — introduced none of them: validation passes as `passed_with_known_red`, and the run's output, the log, the task's history and the pull request name the known-red tests.
fn a_candidate_failing_only_known_red_tests_proceeds_and_records_them(sandbox: &Path) {
    let mut legacy = false;
    for &(case, base, cand_tests, known_red) in KNOWN_RED_CASES {
        let (fx, host) = fx_red_tests(sandbox, base, cand_tests);
        let mut input = fx.validate_input();
        input["base_ref"] = json!(BASE);
        let outcome = action(&host, "candidate_validate", &input);
        let log = log0(&host);
        let recorded: Vec<_> = host
            .history(TASK_ID)
            .into_iter()
            .filter(|ent| ent.event == KNOWN_RED_VALIDATION_EVENT)
            .map(|ent| match ent.decision {
                Some(TaskDecision::KnownRedValidation(known)) => {
                    let ok = ent
                        .note
                        .as_deref()
                        .is_some_and(|nt| nt.starts_with(&known.text("")));
                    assert!(ok, "{case}: {:?}", ent.note);
                    known
                }
                other => panic!("{case}: expected typed decision, got {other:?}"),
            })
            .collect();
        let Some(known_red) = known_red else {
            let err_ctx = format!("{case}: candidate failures need repair");
            let msg = outcome.expect_err(&err_ctx).to_string();
            let held = case == "both-unknown";
            assert_eq!(baseline_red(&msg), held, "{case}: {msg}");
            assert_known_red_refusal(&host, "candidate_validate", case, base, cand_tests, held);
            assert!(recorded.is_empty(), "{case}: {recorded:?}");
            continue;
        };
        let output = outcome.unwrap_or_else(|err| panic!("{case}: {err}"));
        let record = KnownRedValidation {
            command: RED_TESTS.into(),
            base_sha: fx.base_sha.clone(),
            tested_head: fx.candidate.clone(),
            run_id: RUN_ID.into(),
            failures: recorded[0].failures.clone(),
        };
        let expected_ids = named_tests(known_red);
        assert_eq!(record.failures.identities, expected_ids, "{case}");
        fields!(output, case; "decision" => "passed_with_known_red", "commands" => json!([]));
        assert_eq!(output["known_red"], json!([record.clone()]), "{case}");
        assert_eq!(log["failure_kind"], "known_red", "{case}");
        fields!(log["known_red"], case; "identities" => json!(expected_ids));
        assert_eq!(recorded, vec![record], "{case}");
        legacy = !legacy;
        if legacy {
            for ent in locked(&host.history).values_mut().flatten() {
                ent.decision = None;
            }
        }
        open_ok(&fx, &host);
        assert_pr_known_red(&fx, known_red, case);
        let body = fx.forge_state("pr-body").unwrap();
        has!(body, case; &format!("`{RED_TESTS}` fails on base `{}`", fx.base_sha));
    }
}

/// [ORB-15548] Shared failed tests do not waive unexecuted host coverage.
fn known_red_coverage_rows(test: &str, selected: &[&str]) {
    isolated(test, |sandbox| {
        let base = KNOWN_RED_BASE;
        let (su, ss) = (Some("sandbox_unavailable"), Some("self_skipped"));
        let txt = |text: &str| Some(text.to_string());
        let raw_bwrap = "bwrap: No permissions to create new namespace";
        let cases = rows_by_name! {
            "bubblewrap" => (Some(bwrap_notice()), false, false, Some(3), su);
            "seatbelt" => (Some(seatbelt_notice()), false, false, Some(3), su);
            "deferred" => (txt("DEFERRED: sandbox fixture did not run"), false, false, Some(3), ss);
            "skip" => (txt("SKIP: sandbox fixture did not run"), false, false, Some(3), ss);
            "skipping-colon" => (txt("skipping: sandbox fixture"), false, false, Some(3), ss);
            "skipping-space" => (txt("skipping sandbox fixture"), false, false, Some(3), ss);
            "raw-refusal" => (txt(raw_bwrap), false, false, Some(3), su);
            "dropped-deferral" => (Some(bwrap_notice()), true, false, Some(3), su);
            "dropped-skip" => (txt("SKIP: sandbox fixture did not run"), true, false, Some(3), ss);
            "replay-with-notice" => (Some(bwrap_notice()), false, true, Some(3), su);
            "replay-zero-tests" => (None, false, true, Some(0), None);
            "replay-missing-count" => (None, false, true, None, None);
            "replay-missing-tool" => (None, false, true, None, None);
            "replay-executed" => (None, false, true, Some(3), None)
        };
        for (case, notice, dropped, replay, tests_run, reason) in
            cases.into_iter().filter(|row| selected.contains(&row.0))
        {
            let (fx, host) = fx_red_tests(sandbox, &base, Some(&base));
            let gate =
                known_red_coverage_gate(&fx, sandbox, case, notice.as_deref(), dropped, tests_run);
            let cmd = gate.command();
            host.require_commands(&[&cmd]);
            let record = deferral(&fx, &cmd);
            if replay {
                attach_deferred(&host, &record);
            }
            let outcome = action(&host, "candidate_validate", &fx.validate_input());
            let log = log0(&host);
            let missing_tool = case == "replay-missing-tool";
            let expected_exit = if missing_tool { 127 } else { 2 };
            fields!(log, case; "exit_code" => expected_exit, "deferred_sandbox_replay" => replay);
            let mut claim_in = fx.claim_input();
            if replay {
                claim_in["implementation"] = json!({"deferred_sandbox_validation": record});
            }
            let claim = action(&host, "claim_validate", &claim_in);
            if notice.is_none() && tests_run == Some(3) {
                fields!(outcome.unwrap(), case; "decision" => "passed_with_known_red");
                fields!(claim.unwrap(), case; "decision" => "passed_with_known_red");
                continue;
            }
            let failure = outcome.expect_err(case).to_string();
            let claim_fail = claim.expect_err(case).to_string();
            if let Some(reason) = reason {
                let both_red = baseline_red(&failure) && baseline_red(&claim_fail);
                assert!(both_red, "{case}: {failure}");
                let refusal = &log["host_output_refusal"];
                fields!(refusal, case; "reason" => reason, "detail" => notice.as_deref().unwrap());
                fields!(claim_fail_log(&host), case; "host_output_refusal" => *refusal);
                if dropped {
                    let captured = log["output"].as_str().unwrap();
                    has!(captured, case; "truncated");
                    lacks!(captured, case; notice.as_deref().unwrap());
                }
            } else if case == "replay-missing-tool" {
                assert!(env_failure(&failure) && env_failure(&claim_fail), "{case}");
                assert_eq!(log["failure_kind"], "environment", "{case}");
            } else {
                has!(failure, case; "replayed nothing");
                has!(claim_fail, case; "replayed nothing");
            }
            let unrecorded = log["known_red"].is_null() && host.handoffs().is_empty();
            assert!(unrecorded, "{case}");
            let no_kr = host
                .history(TASK_ID)
                .iter()
                .all(|ent| ent.event != KNOWN_RED_VALIDATION_EVENT);
            assert!(no_kr, "{case}");
        }
    });
}

/// [ORB-15427] A claimed leaf applies the owner's known-red rule.
fn claimed_known_red_rows(test: &str, selected: &[&str]) {
    isolated(test, |sandbox| {
        for &(case, base, cand_tests, known_red) in KNOWN_RED_CASES
            .iter()
            .filter(|row| selected.contains(&row.0))
        {
            let (fx, host) = fx_red_tests(sandbox, base, cand_tests);
            let mut input = fx.claim_input();
            let outcome = action(&host, "claim_validate", &input);
            let cache = owner_baseline_cache(&fx);
            let owner_check = |base_sha: &str, failures: &BTreeSet<String>| {
                owner_recheck_known_red(&host, &fx, base_sha, failures)
            };
            let Some(known_red) = known_red else {
                let msg = outcome.expect_err(case).to_string();
                let identical = msg.contains("failed identically");
                assert!(!baseline_red(&msg) && !identical, "{case}: {msg}");
                assert!(host.handoffs().is_empty(), "{case}");
                assert_known_red_refusal(&host, "claim_validate", case, base, cand_tests, false);
                let claimed = named_tests(cand_tests.unwrap()).into_iter().collect();
                let refusal = owner_check(&fx.base_sha, &claimed).expect_err(case);
                let needle = "does not fail `test orbit-core::runtime";
                let says = |rsn: &str| rsn.contains(needle);
                let contradicted =
                    matches!(&refusal, KnownRedUnconfirmed::Contradicted(rsn) if says(rsn));
                assert!(contradicted, "{case}: {refusal:?}");
                continue;
            };
            let output = outcome.unwrap_or_else(|err| panic!("{case}: {err}"));
            fields!(output, case; "decision" => "passed_with_known_red", "commands" => json!([]));
            let recs: Vec<KnownRedValidation> =
                serde_json::from_value(output["known_red"].clone()).unwrap();
            assert_eq!(recs.len(), 1, "{case}: {recs:?}");
            assert_eq!(recs[0].command, RED_TESTS, "{case}");
            assert_eq!(recs[0].base_sha, fx.base_sha, "{case}");
            assert_eq!(recs[0].tested_head, fx.candidate, "{case}");
            let expected = named_tests(known_red);
            assert_eq!(recs[0].failures.identities, expected, "{case}");
            let path = "validation/claim-landing/0.json";
            let log: HandoffValidationLog =
                serde_json::from_slice(&locked(&host.claim_log_contents)[path]).unwrap();
            assert_eq!(log.exit_code, 2, "{case}");
            let report = log.known_red.unwrap();
            assert_eq!(report.base_sha, fx.base_sha, "{case}");
            let reported = |test: &String| report.failures.contains(test);
            assert!(expected.iter().all(reported), "{case}");
            let confirmed = owner_check(&fx.base_sha, &report.failures);
            assert_eq!(confirmed, Ok(report.failures.clone()), "{case}");
            let off_base = owner_check(&fx.candidate, &report.failures).expect_err(case);
            let cand = &fx.candidate;
            let hist_msg = format!("base {cand} is not in the history of this owner's {BASE}");
            let says = |rsn: &str| rsn.contains(&hist_msg);
            let inc = matches!(&off_base, KnownRedUnconfirmed::Inconclusive(rsn) if says(rsn));
            assert!(inc, "{case}: {off_base:?}");
            assert!(!cache.exists(), "{case}: the owner ran nothing");
            host.ship_pr();
            locked(&host.claim_log_contents).clear();
            let pending = claim_ok(&host, &input);
            fields!(pending, case; "publication" => "pending");
            assert_eq!(pending["decision"], "passed_with_known_red", "{case}");
            assert_eq!(pending["known_red"], output["known_red"], "{case}");
            let mut open = open_in(&fx);
            open["claim_validation"] = pending.clone();
            pr_open_ok(&host, &open);
            assert_pr_known_red(&fx, known_red, case);
            (input["pull_request"], input["prevalidated"]) = (json!(PR_NUMBER), pending);
            let pinned_out = claim_ok(&host, &input);
            fields!(pinned_out, case; "decision" => "passed_with_known_red");
            let pinned: HandoffValidationLog =
                serde_json::from_slice(&locked(&host.claim_log_contents)[path]).unwrap();
            assert_eq!(pinned.exit_code, 2, "{case}");
            assert_eq!(pinned.known_red, Some(report), "{case}");
        }
    });
}

/// [ORB-15375] Captured output keeps only a head and a tail, so a failure in the middle of a long run never reaches the log.
fn a_failure_only_the_truncated_middle_names_still_requires_candidate_repair(sandbox: &Path) {
    let base = ["suite::broken", "suite::flaky"];
    let (fx, host) = fx_red_tests(sandbox, &base, Some(&base));
    let pad = "padding line that names no failure\n".repeat(8 * 1024);
    let middle = format!(
        "{}--- STDOUT: orbit-core::runtime suite::added ---\n\
         scenario completion1335: cancellation during nested execution\n\
         --- STDERR: orbit-core::runtime suite::added ---\n\
         thread 'suite::added' panicked at fixture.rs:1335:9:\n\
         nested assertion failed: child completion must retain its cause\n\
         left: cancelled\nright: completed\n\
         PASS [   0.001s] orbit-core::runtime unrelated\n",
        nextest_failures(&["suite::added"])
    );
    let body = format!(
        "{}{pad}{middle}{pad}{}",
        nextest_failures(&base[..1]),
        nextest_failures(&base[1..])
    );
    let cand = fx.commit("failing.txt", &body);
    let msg = validate_err(&fx, &host);
    assert!(!baseline_red(&msg), "{msg}");
    let log = log0(&host);
    fields!(log, "middle"; "tested_head" => cand.as_str(), "base_sha" => fx.base_sha.as_str());
    assert_eq!(log["failure_kind"], "candidate");
    let captured = log["output"].as_str().unwrap_or_default();
    assert!(captured.len() <= 256 * 1024 + 1024);
    has!(captured, "middle"; "truncated", "suite::added", "scenario completion1335");
    has!(captured, "middle"; "nested assertion failed: child completion must retain its cause");
    has!(captured, "middle"; "left: cancelled", "right: completed");
    let claim_msg = claim_err(&host, &fx.claim_input());
    assert!(!baseline_red(&claim_msg), "{claim_msg}");
    let claim = claim_fail_log(&host);
    fields!(claim, "claim-mid"; "tested_head" => cand.as_str(), "base_sha" => fx.base_sha.as_str());
    assert_eq!(claim["failure_kind"], log["failure_kind"]);
    assert_eq!(claim["failures"], log["failures"]);
    assert_eq!(claim["output"], log["output"]);
    assert!(log["baseline"]["log"].as_str().is_some());
    let added = json!("test orbit-core::runtime suite::added");
    assert!(log["failures"].as_array().unwrap().contains(&added));
    assert!(history_events(&host, KNOWN_RED_VALIDATION_EVENT).is_empty());
}

fn a_red_base_during_pr_revalidation_holds_the_task(sandbox: &Path) {
    let (fx, host) = fx_red_lint(sandbox, &sandbox.join("lint-runs"));
    host.publish_pr(TASK_ID);
    host.set_status(TASK_ID, TaskStatus::Review);
    let remote_before = fx.remote_tip(BRANCH);
    let hold = BaselineRedHold {
        base_ref: BASE.into(),
        base_sha: fx.base_sha.clone(),
        command: RED_LINT.into(),
        run_id: RUN_ID.into(),
        selection: None,
        failures: Default::default(),
    };
    let diag = hold.text("the rebased candidate shares the base failure");
    let handoff = failure_handoff_ok(&fx, &host, "re_review_validate", "baseline_red", &diag);
    fields!(handoff, "reval-hold"; "decision" => "held_baseline_red", "pr_created" => false);
    status_is(&host, TaskStatus::Backlog, "reval-hold");
    assert_eq!(fx.remote_tip(BRANCH), remote_before);
    let note = assert_baseline_hold_recorded(&host, &hold);
    assert_failure_comment(&last_comment(&host));
    assert!(note.contains(&format!("existing PR #{PR_NUMBER} remains")));
    assert_baseline_hold_lifts_on_clean_base(&fx, &host, &hold);
}

fn a_network_flake_is_rerun_before_the_candidate_is_judged(
    sandbox: &Path,
    fx: &Fixture,
    host: &DeliveryHost,
) {
    let attempts = sandbox.join("attempts");
    let flaky = format!(
        "echo try >> '{0}'; [ $(wc -l < '{0}') -gt 1 ] || \
         {{ echo 'curl: (6) Could not resolve host: forge.invalid' >&2; exit 6; }}",
        attempts.display()
    );
    host.require_commands(&[&flaky]);
    assert_eq!(validate_ok(fx, host)["decision"], "passed");
    assert_eq!(line_count(&attempts), 2);
    fields!(log0(host), "flaky"; "network_retries" => 1, "exit_code" => 0);
    let offline = sandbox.join("offline");
    let down = format!(
        "test ! -e {FEATURE} || {{ echo try >> '{}'; \
         echo 'curl: (7) Failed to connect to forge.invalid port 443' >&2; exit 7; }}",
        offline.display()
    );
    host.require_commands(&[&down]);
    let msg = validate_err(fx, host);
    let transient = msg.contains("[transient_failure]");
    assert!(!baseline_red(&msg) && transient, "{msg}");
    assert_eq!(line_count(&offline), 3);
    let log = log0(host);
    fields!(log, "offline"; "network_retries" => 2, "failure_kind" => "transient");
    assert_eq!(log["baseline"]["decision"], "passed");
}

fn network_inconclusive_candidate_with_stopped_base_reports_environment(
    fx: &Fixture,
    host: &DeliveryHost,
) {
    let net_err = "curl: (6) Could not resolve host: forge.invalid";
    let env_cls = ClaimFailureClass::Environment;
    let tr_cls = ClaimFailureClass::Transient;
    let stopped = &["was stopped", "process terminated with"][..];
    for (case, base_cmd, is_env, class, kind, base_dec, extra) in rows_by_name! {
        "stopped-base" => ("kill -KILL $$", true, env_cls, "environment", "inconclusive", stopped);
        "healthy-base" => ("exit 0", false, tr_cls, "transient", "passed", &[][..])
    } {
        let cmd =
            format!("if test -e {FEATURE}; then echo '{net_err}' >&2; exit 6; else {base_cmd}; fi");
        route_err(fx, host, &cmd, |route, msg| {
            let ctx = format!("{case}/{route}");
            assert_eq!(env_failure(msg), is_env, "{ctx}: {msg}");
            assert_eq!(claim_class(msg), Some(class), "{ctx}: {msg}");
            assert!(!baseline_red(msg), "{ctx}: {msg}");
            if is_env {
                lacks!(msg, &ctx; "[transient_failure]");
            }
            has!(msg, &ctx; "Could not reach the network after 2 retries", net_err);
            has_all(msg, extra, &ctx);
            let (log, base) = failed_validation_logs(host, route);
            fields!(log, &ctx; "failure_kind" => kind, "network_retries" => 2);
            assert_eq!(log["network_evidence"], net_err, "{ctx}");
            assert_eq!(log["baseline"]["decision"], base_dec, "{ctx}: {log}");
            if is_env {
                assert_eq!(log["baseline"]["cached"], false, "{ctx}: {log}");
                let reason = log["baseline"]["reason"].as_str().unwrap();
                has!(reason, &ctx; "[validation_environment]", "was stopped");
                has!(base["inconclusive"].as_str().unwrap(), &ctx; "[validation_environment]");
            }
        });
    }
}

fn a_claimed_candidate_on_a_red_base_fails_typed_with_both_logs(sandbox: &Path) {
    let (fx, host) = fx_red_lint(sandbox, &sandbox.join("lint-runs"));
    let msg = claim_err(&host, &fx.claim_input());
    let hold = BaselineRedHold::from_text(&msg).unwrap();
    assert_eq!(hold.base_ref, BASE);
    assert_eq!(hold.base_sha, fx.base_sha);
    assert_eq!(hold.command, RED_LINT);
    assert_claim_both_logs_and_empty_handoffs(&host);
}

/// [ORB-14257] A claimed leaf's required command that still cannot reach the network after its reruns, on a base that passes, says nothing about the candidate: it fails typed `transient`, so the leaf releases its claim instead of blocking the task, and the owner is still sent both logs.
fn a_claimed_candidate_that_cannot_reach_the_network_fails_transient(sandbox: &Path) {
    let cmd = concat!(
        "test ! -e src/feature.txt || ",
        "{ echo 'curl: (6) Could not resolve host: forge.invalid' >&2; exit 6; }",
    );
    let (fx, host) = fx_host_requiring(sandbox, &[cmd]);
    let msg = claim_err(&host, &fx.claim_input());
    let transient = Some(ClaimFailureClass::Transient);
    assert_eq!(claim_class(&msg), transient, "{msg}");
    assert!(!baseline_red(&msg), "{msg}");
    assert_claim_both_logs_and_empty_handoffs(&host);
}

fn a_pr_claim_validates_before_publication_and_pins_after_it(
    sandbox: &Path,
    fx: &Fixture,
    host: &DeliveryHost,
) {
    host.ship_pr();
    let runs = sandbox.join("runs");
    host.require_commands(&[&format!("echo ran >> '{}'; echo suite-ok", runs.display())]);
    let mut input = fx.claim_input();
    let pending = claim_ok(host, &input);
    fields!(pending, "pending"; "decision" => "passed", "publication" => "pending");
    fields!(pending, "pending"; "candidate" => Value::Null, "tested_head" => fx.candidate.as_str());
    assert!(locked(&host.claim_logs).is_empty(), "nothing attached");
    input["pull_request"] = json!(PR_NUMBER);
    let mut moved = pending.clone();
    moved["tested_head"] = json!(fx.base_sha);
    input["prevalidated"] = moved;
    has!(claim_err(host, &input), "moved-head"; "rerun validation");
    input["prevalidated"] = pending;
    let pinned = claim_ok(host, &input);
    assert_eq!(pinned["decision"], "passed");
    assert_eq!(pinned["validation"].as_array().unwrap().len(), 1);
    assert_eq!(locked(&host.claim_logs).len(), 1);
    assert_eq!(line_count(&runs), 1);
    let handoff_in = json!({
        "workspace_path": fx.repo, "base_sync": "local", "base_sha": fx.base_sha,
        "pull_request": PR_NUMBER, "candidate": pinned["candidate"],
        "validation": pinned["validation"],
    });
    action_ok(host, "claim_handoff", &handoff_in);
    assert_eq!(locked(&host.handoffs).len(), 1);
}

// Conflicting reviewed head at completion [ORB-13890]
fn a_conflicting_reviewed_pr_is_rebased_for_re_review_then_completes(
    fx: &Fixture,
    host: &DeliveryHost,
) {
    fx.advance_base();
    fx.script_checks(&["dirty"]);
    has!(complete_err(host, &fx.complete_input()), "dirty"; "review_gate_stale");
    assert_eq!(fx.head(), fx.candidate, "the checkout is untouched");
    let mut input = fx.complete_input();
    input["re_review_on_conflict"] = json!(true);
    let rebased = complete_ok(host, &input);
    fields!(rebased, "rebased"; "re_review_required" => true, "completed_task_ids" => json!([]));
    assert_eq!(rebased["merge"]["merged"], false);
    let cp = &rebased["rebased"];
    let rebased_head = cp["head_sha"].as_str().unwrap().to_string();
    assert!(rebased_head == fx.head() && rebased_head != fx.candidate && cp["rewritten"] == true);
    assert_eq!(fx.remote_tip(BRANCH), fx.candidate);
    assert_no_merge_or_landing(fx, host, TaskStatus::Review, "rebase");
    let push_in = json!({
        "workspace_path": fx.repo, "job_run_id": RUN_ID, "completed_task_ids": [TASK_ID],
        "branch": cp["head"], "rewrite_performed": cp["rewritten"],
        "rewrite_head_before": cp["head_sha_before"],
        "expected_remote_sha": cp["remote_sha_before"],
    });
    assert_eq!(push_ok(host, &push_in)["local_sha"], rebased_head);
    assert_eq!(fx.remote_tip(BRANCH), rebased_head);
    fx.script_checks(&["success"]);
    let mut reviewed = fx.complete_input();
    reviewed["published_head_sha"] = json!(rebased_head);
    reviewed["reviewed_head_sha"] = json!(rebased_head);
    let completed = complete_ok(host, &reviewed);
    assert!(completed["re_review_required"] == false && completed["merge"]["merged"] == true);
    assert_eq!(fx.merge_requests(), squash(&rebased_head));
    assert_eq!(host.landings().len(), 1);
    assert_eq!(host.landings()[0].reviewed_head_sha, rebased_head);
    status_is(host, TaskStatus::Done, "re-reviewed");
}

/// ORB-14344's shape: completion's rebase conflicts on base B, recovery certifies the candidate on B, and the base advances to B' before the retry, which re-pins to B'.
fn a_recovered_completion_rebase_follows_a_clean_base_advance_and_lands(
    fx: &Fixture,
    host: &DeliveryHost,
) {
    fx.commit_on_base(FEATURE, "base change\n");
    let base = fx.local_tip(BASE);
    fx.script_checks(&["dirty", "dirty", "success"]);
    let input = completion_with_step(fx);
    let conflict = completion_conflict(action(host, "pr_complete", &input));
    assert_eq!(conflict.target_base_sha, base);
    let recovered = recover_completion(fx, host, &conflict, "resolved\n");
    fx.commit_on_base("other.txt", "advanced\n");
    let advanced = fx.local_tip(BASE);
    let forged = json!({
        "workspace_path": fx.repo, "job_run_id": RUN_ID, "completed_task_ids": [TASK_ID],
        "step_id": COMPLETE_STEP, "head": BRANCH, "head_sha": fx.candidate, "base": BASE,
        "base_ref": BASE, "base_sha": advanced, "remote_sha": "0".repeat(40),
        "commits_behind": 2, "sync_required": true,
    });
    let forged_err = action_err(host, "git_rebase", &forged).to_string();
    has!(forged_err, "forged"; "provenance does not match");
    assert_eq!(fx.head(), recovered, "the refusal touches nothing");
    let completed = complete_ok(host, &input);
    let landed = fx.head();
    assert!(landed != recovered && is_ancestor(&fx.repo, &advanced, &landed));
    assert_file(fx, FEATURE, "resolved\n", "landed");
    assert_eq!(completed["merge"]["merged"], true);
    assert_landed_exactly(fx, host, &landed, "landed");
    let certs = host.recovery_certificates();
    let [_, (_, step, chased)] = certs.as_slice() else {
        panic!("expected the recovery and its chase, got {certs:#?}");
    };
    assert_eq!(step, COMPLETE_STEP);
    let (cand, adv) = (fx.candidate.as_str(), advanced.as_str());
    fields!(chased, "chase"; "head_sha" => landed.as_str(), "head_sha_before" => cand);
    fields!(chased, "chase"; "target_base_sha" => adv, "base_sha" => adv);
    fields!(chased, "chase"; "chased_from" => recovered.as_str(), "recovery_attempt" => 2);
}

fn conflicting_base_advances_after_recovery_are_chased_until_the_bound(
    fx: &Fixture,
    host: &DeliveryHost,
) {
    fx.commit_on_base(FEATURE, "base change 0\n");
    fx.script_checks(&["dirty"]);
    let input = completion_with_step(fx);
    let conflict = completion_conflict(action(host, "pr_complete", &input));
    let mut recovered = recover_completion(fx, host, &conflict, "resolved 0\n");
    let mut chased = 0;
    let exhausted = loop {
        assert!(chased <= 5, "the chase must be bounded");
        fx.commit_on_base(FEATURE, &format!("base change {}\n", chased + 1));
        let advanced = fx.local_tip(BASE);
        let conflict = match action(host, "pr_complete", &input) {
            Err(OrbitError::RecoverableVcsConflict(conflict)) => conflict,
            Err(err) => break err,
            Ok(out) => panic!("a conflicting chase cannot merge: {out:#}"),
        };
        assert_eq!(conflict.target_base_sha, advanced);
        assert_eq!(rebase_state(&fx.repo, "orig-head"), fx.candidate);
        assert!(conflict.diagnostic.contains(&recovered), "{conflict:?}");
        chased += 1;
        recovered = recover_completion(fx, host, &conflict, &format!("resolved {chased}\n"));
    };
    assert_base_chase_exhausted(&exhausted, "first-run");
    assert_eq!(chased, 2, "ORB-21441: one attempt, two chases");
    assert!(fx.head() == recovered && fx.git(&["status", "--porcelain"]).is_empty());
    assert_no_merge_or_landing(fx, host, TaskStatus::Review, "chase");
    let retry = "jrun-chase-retry";
    let mut resumed = completion_retry_input(host, &input, RUN_ID, retry);
    for chase in 1..=2 {
        let conflict = completion_conflict(action(host, "pr_complete", &resumed));
        recover_completion_in_run(fx, host, &conflict, &format!("retry {chase}\n"), retry);
        fx.commit_on_base(FEATURE, &format!("base during retry {chase}\n"));
    }
    let attempts = |run: &str| {
        host.rebase_recovery_attempts(run, COMPLETE_STEP)
            .unwrap()
            .len()
    };
    assert_base_chase_exhausted(&action_err(host, "pr_complete", &resumed), "resumed");
    assert_eq!(attempts(retry), 2);
    let final_retry = "jrun-chase-stable";
    resumed = completion_retry_input(host, &input, retry, final_retry);
    let conflict = completion_conflict(action(host, "pr_complete", &resumed));
    recover_completion_in_run(fx, host, &conflict, "resolved after yield\n", final_retry);
    fx.script_checks(&["dirty", "success"]);
    assert_eq!(complete_ok(host, &resumed)["merge"]["merged"], true);
    status_is(host, TaskStatus::Done, "chase-stable");
    assert_eq!(attempts(RUN_ID), chased + 1);
    assert_eq!(attempts(final_retry), 1);
}

fn required_validation_without_commands_is_a_no_op(fx: &Fixture, host: &DeliveryHost) {
    fx.write_repo("untracked.txt", "left behind\n");
    let validated = validate_ok(fx, host);
    fields!(validated, "no-op"; "decision" => "skipped_no_required_commands", "branch" => BRANCH);
    fields!(validated, "no-op"; "commands" => json!([]), "validation" => json!([]));
    let (cand, base) = (fx.candidate.as_str(), fx.base_sha.as_str());
    fields!(validated, "no-op"; "tested_head" => cand, "base_sha" => base);
    assert!(validated.get("tested_tree").is_none() && locked(&host.artifacts).is_empty());
}

fn claimed_validation_without_commands_is_a_recorded_no_op(fx: &Fixture, host: &DeliveryHost) {
    let input = fx.claim_input();
    let validated = claim_ok(host, &input);
    fields!(validated, "claimed"; "decision" => "skipped_no_required_commands");
    fields!(validated, "claimed"; "commands" => json!([]), "validation" => json!([]));
    assert_eq!(validated["tested_head"], fx.candidate);
    assert!(validated["note"].is_string() && locked(&host.claim_logs).is_empty());
    let mut handoff_in = input;
    handoff_in["candidate"] = validated["candidate"].clone();
    handoff_in["validation"] = validated["validation"].clone();
    let handed = action_ok(host, "claim_handoff", &handoff_in);
    fields!(handed, "handed"; "handed_off" => true, "merged" => false);
    let handoffs = locked(&host.handoffs);
    assert_eq!(handoffs.len(), 1);
    assert!(handoffs[0].validation.is_empty());
    assert_eq!(handoffs[0].candidate.candidate.commit, fx.candidate);
    let delivery = &handoffs[0].candidate.delivery;
    assert_eq!(*delivery, HandoffDelivery::LocalCandidate);
    assert!(!handoffs[0].execution_summary.contains("validation passed"));
}

/// A leaf that ran the before-PR gate hands its review off as typed evidence for the exact candidate, and a leaf without it reports `not_required` rather than inventing a review [ORB-13895].
fn claimed_handoff_carries_before_pr_evidence_only_for_its_candidate(
    fx: &Fixture,
    host: &DeliveryHost,
) {
    let mut input = claim_handoff_in(fx, host, "local");
    input["base_sha"] = json!(fx.base_sha);
    let evidence = |head: &str| {
        json!({
            "attempt_id": "attempt-1", "verdict": "accept_with_fixes",
            "reviewed_head_sha": head, "reviewed_base_sha": fx.base_sha,
            "reviewer_commit": head, "reviewer_crew": "reviewer", "reviewer_run_id": "leaf-run",
            "certificate": {"path": "review-gate.json", "sha256": "0".repeat(64)},
        })
    };
    let mut moved = input.clone();
    moved["review_evidence"] = evidence(&fx.base_sha);
    let denied = action_err(host, "claim_handoff", &moved);
    assert!(matches!(denied, OrbitError::PolicyDenied(_)));
    assert!(host.handoffs().is_empty());
    let mut reviewed = input.clone();
    reviewed["review_evidence"] = evidence(&fx.candidate);
    action_ok(host, "claim_handoff", &reviewed);
    action_ok(host, "claim_handoff", &input);
    let handoffs = locked(&host.handoffs);
    assert_eq!(handoffs[0].review.policy, ReviewTiming::BeforePr);
    let carried = handoffs[0].review.evidence().unwrap();
    assert_eq!(carried.reviewed_head_sha, fx.candidate);
    assert_eq!(carried.verdict, ReviewVerdict::AcceptWithFixes);
    assert_eq!(handoffs[1].review.policy, ReviewTiming::None);
    let disposition = &handoffs[1].review.disposition;
    assert_eq!(*disposition, HandoffReviewDisposition::NotRequired);
}

fn claimed_handoff_without_logs_is_refused_when_commands_are_required(sandbox: &Path) {
    let (fx, host) = fx_host_requiring(sandbox, &["true"]);
    let mut input = fx.claim_input();
    let validated = claim_ok(&host, &input);
    assert!(validated["decision"] == "passed" && locked(&host.claim_logs).len() == 1);
    (input["candidate"], input["validation"]) = (validated["candidate"].clone(), json!([]));
    let denied = action_err(&host, "claim_handoff", &input);
    assert!(matches!(denied, OrbitError::PolicyDenied(_)));
    assert!(host.handoffs().is_empty());
}

fn a_failure_handoff_releases_the_run_s_review_attempts_even_for_a_bundle(sandbox: &Path) {
    let fx = Fixture::new(sandbox);
    let host = DeliveryHost::new(&fx.repo, TaskStatus::Review);
    host.publish_pr(TASK_ID);
    let admit = |attempt: &str| admitted_review(attempt, "ws/T-LANDING/agent-main/jrun-landing");
    let timeout = "reviewer exceeded its wall clock";
    let mut input = failure_input(&fx, "re_review", "pipeline_step_failed", timeout);
    input["pipeline"]["review_gate_admit"] = admit("rvw-first-1");
    input["pipeline"]["re_review_gate_admit"] = admit("rvw-first-2");
    let handoff = handoff_ok(&host, &input);
    let released: Vec<_> = host
        .releases()
        .into_iter()
        .map(|req| (req.run_id, req.attempt_id))
        .collect();
    let expected = [
        (RUN_ID.into(), "rvw-first-1".into()),
        (RUN_ID.into(), "rvw-first-2".into()),
    ];
    assert_eq!(released, expected);
    status_is(&host, TaskStatus::Review, &handoff.to_string());
    assert_eq!(pr_head(&fx), None);
    let bundle = json!({
        "failed_step_id": "review_gate", "error_code": "pipeline_step_failed",
        "error_message": timeout, "run_id": "jrun-bundle",
        "job_input": {"task_ids": [TASK_ID, "T-BUNDLED"]},
        "pipeline": {"review_gate_admit": admit("rvw-bundle-1")},
    });
    handoff_err(&host, &bundle);
    let last = host.releases().last().map(|req| req.attempt_id.clone());
    assert_eq!(last.as_deref(), Some("rvw-bundle-1"));
}

/// [ORB-17710] A `worktree` step that fails before its checkpoint leaves the run without a checkout.
fn a_worktree_step_failure_ends_the_failure_hook_as_no_candidate(
    fx: &Fixture,
    host: &DeliveryHost,
) {
    let remote_before = fx.remote_tip(BRANCH);
    host.fail("test_stub_worktree", WORKTREE_FAILURE);
    let err = run_shipped_worktree_failure(host).unwrap_err();
    has!(err, "worktree"; WORKTREE_FAILURE);
    lacks!(err, "worktree"; "missing pipeline.worktree checkpoint");
    let checkpoints = host.failure_checkpoints();
    let [(act, failed_step, output)] = checkpoints.as_slice() else {
        panic!("the hook completes once and is checkpointed: {checkpoints:?}");
    };
    assert_eq!(act, "pr_failure_handoff");
    assert_eq!(failed_step, "worktree");
    assert_eq!(output["decision"], "no_candidate", "{output}");
    assert_eq!(pr_head(fx), None);
    assert_eq!(fx.remote_tip(BRANCH), remote_before);
    status_is(host, TaskStatus::InProgress, "worktree");
}

/// [ORB-17710] The no-op closes the run's admitted review attempts first and touches nothing else.
fn a_failure_before_the_worktree_checkpoint_releases_reviews_and_a_later_gap_is_refused(
    fx: &Fixture,
    host: &DeliveryHost,
) {
    let admission = admitted_review("rvw-worktree-1", "ws/T-LANDING/agent-main/jrun-landing");
    let input = json!({
        "failed_step_id": "worktree", "error_code": "pipeline_step_failed",
        "error_message": WORKTREE_FAILURE, "run_id": RUN_ID,
        "job_input": {"task_ids": [TASK_ID]}, "pipeline": {"review_gate_admit": admission},
    });
    assert_eq!(handoff_ok(host, &input)["decision"], "no_candidate");
    assert_released(host, &["rvw-worktree-1"], "before-worktree");
    assert_eq!(pr_head(fx), None, "no PR is opened");
    status_is(host, TaskStatus::InProgress, "before-worktree");
    let later = json!({
        "failed_step_id": "implement_bundle", "error_code": "pipeline_step_failed",
        "error_message": "implementer exited", "run_id": RUN_ID,
        "job_input": {"task_ids": [TASK_ID]}, "pipeline": {},
    });
    has!(handoff_err(host, &later), "later-gap"; "missing pipeline.worktree checkpoint");
}

/// Owner revalidation records only uncovered reviewer paths, with review provenance.
#[test]
fn review_revalidation_widening() {
    isolated("review_revalidation_widening", |sandbox| {
        let quoted_files = &[
            ("docs/café.md", "already covered\n"),
            ("docs/new\nline.md", "newline name\n"),
            ("docs/quote\".md", "quote name\n"),
            ("docs/trailing.md ", "trailing space\n"),
        ][..];
        let quoted_uncov = &["docs/new\nline.md", "docs/quote\".md", "docs/trailing.md "][..];
        let rows = rows_by_name! {
            "review_revalidation_widens_selectors_for_a_reviewer_change_outside_task_ownership" => (
                &["file:src/feature.txt"][..], &[("docs/fix.md", "reviewer fix\n")][..],
                &["docs/fix.md"][..], true
            );
            "review_revalidation_preserves_quoted_reviewer_filenames" => (
                &["file:src/feature.txt", "file:docs/café.md"][..],
                quoted_files, quoted_uncov, false
            )
        };
        for (name, selectors, files, uncovered, revalidate) in rows {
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
                assert_eq!(fx.head(), fixed_head, "{name}: no new commit");
                let paths: Vec<_> = uncovered.iter().map(ToString::to_string).collect();
                let expected = vec![(
                    TASK_ID.into(),
                    ContextWideningStep::Review,
                    "candidate_validate".into(),
                    paths,
                )];
                assert_eq!(host.widenings(), expected, "{name}");
                if revalidate {
                    action_ok(&host, "candidate_validate", &input);
                    assert_eq!(host.widenings().len(), 1, "{name}: owned paths");
                }
            });
        }
    });
}

/// [ORB-13989] A reviewer commit that fails owner revalidation rejects the candidate.
fn a_failed_review_revalidation_rejects_and_preserves_both_commits(
    fx: &Fixture,
    host: &DeliveryHost,
) {
    let fixed_head = fx.commit(FEATURE, "reviewer fix\n");
    let err_msg = "required validation 'make test' did not pass";
    let mut input = sync_handoff(fx, "review_validate", "pipeline_step_failed", err_msg);
    input["pipeline"]["review_gate_admit"] =
        admitted_review("rvw-fixes-1", "ws/T-LANDING/agent-main/jrun-landing");
    input["pipeline"]["review_gate_settle"] = json!({
        "gate": "passed", "verdict": "accept_with_fixes", "reviewed_head_sha": fixed_head,
        "implementation_head_sha": fx.candidate, "reviewer_fixed": true,
    });
    let handoff = handoff_ok(host, &input);
    fields!(handoff, "reval"; "decision" => "blocked_review_gate");
    assert_eq!(handoff["partial_repair_commit"], Value::Null);
    assert_eq!(fx.head(), fixed_head);
    assert_eq!(fx.git(&["rev-parse", "HEAD^"]), fx.candidate);
    assert_eq!(fx.remote_tip(BRANCH), fixed_head);
    assert_eq!(pr_head(fx), None);
    status_is(host, TaskStatus::Blocked, "reval-reject");
    let history = host.history(TASK_ID);
    let failures: Vec<_> = history
        .iter()
        .filter_map(|ent| {
            orbit_types::workflow::RecordedReviewFixValidationFailure::from_entry(ent)
                .map(|fail| (ent, fail))
        })
        .collect();
    assert_eq!(failures.len(), 1);
    let (ent, fail) = &failures[0];
    assert_eq!((fail.schema_version, fail.run_id.as_str()), (1, RUN_ID));
    assert_eq!(fail.attempt_id.as_deref(), Some("rvw-fixes-1"));
    assert_eq!(fail.candidate_commit, fixed_head);
    assert!(ent.decision.is_none(), "no new task decision shape");
    let comments = host.comments(TASK_ID);
    let comment = comments.last().unwrap();
    assert_failure_comment(&comment.message);
    assert_eq!((ent.at, &ent.by), (comment.at, &comment.by));
    let times = orbit_types::workflow::review_fix_validation_failure_times(&history, &comments);
    assert_eq!(times, vec![comment.at]);
    let legacy = TaskComment {
        actor: None,
        at: comment.at,
        by: "system".into(),
        operation_id: None,
        message: concat!(
            "## Review gate escalation\n\nVerdict: `reject`. ",
            "The reviewer's fixes did not pass owner revalidation.",
        )
        .into(),
    };
    assert!(orbit_types::workflow::review_fix_validation_failure_times(&[], &[legacy]).is_empty());
    assert_released(host, &["rvw-fixes-1"], "reval-reject");
}

fn a_reviewer_timeout_preserves_its_candidate_and_requeues_without_blocking(
    fx: &Fixture,
    host: &DeliveryHost,
) {
    let code = ReviewGateRefusal::TimeoutIncomplete.error_code();
    let msg = "review_timeout_incomplete: reviewer exceeded its wall clock";
    let mut input = sync_handoff(fx, "review", code, msg);
    input["pipeline"]["review_gate_admit"] = admitted_review("rvw-partial", "lineage");
    let handoff = handoff_ok(host, &input);
    assert_eq!(handoff["decision"], "incomplete_review_timeout");
    status_is(host, TaskStatus::Backlog, "reviewer-timeout");
    assert_eq!(fx.remote_tip(BRANCH), fx.candidate);
    assert_eq!(pr_head(fx), None);
}

fn an_external_evidence_handoff_holds_while_a_substantive_rejection_blocks(sandbox: &Path) {
    let (fx, host) = fx_host(sandbox);
    seed_evidence_hold(&fx, &host, "rvw-held", true);
    let mut input = awaiting_evidence_in(&fx, "review_awaiting_evidence: native macOS run");
    let (wait, blk) = ("awaiting_review_evidence", "blocked_review_gate");
    let (inp, bld) = (TaskStatus::InProgress, TaskStatus::Blocked);
    assert_handoff_outcome(&host, &input, wait, inp, "held");
    assert_eq!(pr_head(&fx), None);
    input["failed_step_id"] = json!("review_gate_settle");
    input["error_code"] = json!(ReviewGateRefusal::Blocked.error_code());
    input["error_message"] = json!("review_gate_blocked: changes_required; wrong approach");
    assert_handoff_outcome(&host, &input, blk, bld, "rejected");
    let (forged_fx, forged_host) = fx_host(sandbox);
    seed_evidence_hold(&forged_fx, &forged_host, "rvw-forged", false);
    let forged_in = awaiting_evidence_in(&forged_fx, "review_awaiting_evidence: native macOS run");
    assert_handoff_outcome(&forged_host, &forged_in, blk, bld, "forged");
}

/// ORB-14651: a requeued evidence-held task is admitted again by a later run.
fn an_admission_refusal_for_held_evidence_stays_held_not_escalated(
    fx: &Fixture,
    host: &DeliveryHost,
) {
    const RERUN_ID: &str = "jrun-landing-rerun";
    locked(&host.tasks).get_mut(TASK_ID).unwrap().job_run_id = Some(RERUN_ID.into());
    let hold = seed_evidence_hold(fx, host, "rvw-held", true);
    let waiting =
        "review_awaiting_evidence: named external checks have not arrived for the held candidate";
    let mut input = awaiting_evidence_in(fx, waiting);
    input["run_id"] = json!(RERUN_ID);
    input["pipeline"]["worktree"]["job_run_id"] = json!(RERUN_ID);
    let (wait, blk) = ("awaiting_review_evidence", "blocked_review_gate");
    let (inp, bld) = (TaskStatus::InProgress, TaskStatus::Blocked);
    assert_handoff_outcome(host, &input, wait, inp, "held");
    assert_eq!(pr_head(fx), None);
    let mut other = hold.clone();
    other["candidate"]["commit"] = json!("0".repeat(40));
    write_evidence_hold(host, &other);
    assert_handoff_outcome(host, &input, blk, bld, "stale");
    write_evidence_hold(host, &hold);
    host.set_status(TASK_ID, inp);
    input["error_code"] = json!("pipeline_step_failed");
    assert_handoff_outcome(host, &input, blk, bld, "ORB-15714");
    host.set_status(TASK_ID, inp);
    input["error_message"] = json!("review_gate_stale: completion rebased a reviewed head");
    assert_handoff_outcome(host, &input, blk, bld, "substantive");
}

// Fixtures
fn fixture_push_refuses_non_file_transports_without_network(fx: &Fixture, host: &DeliveryHost) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("https://{}/remote.git", listener.local_addr().unwrap());
    fx.git(&["remote", "set-url", "origin", &url]);
    let refusal = fixture_push_refusal(fx);
    assert!(refusal.starts_with("refusing fixture push to non-local origin"));
    for clear_var in [false, true] {
        let mut cmd = crate::git_test_support::command();
        cmd.args(["push", "origin", BRANCH]).current_dir(&fx.repo);
        if clear_var {
            cmd.env_remove("GIT_ALLOW_PROTOCOL");
        }
        let out = cmd.output().unwrap();
        assert!(!out.status.success());
        has!(String::from_utf8_lossy(&out.stderr), "push"; "transport 'https' not allowed");
    }
    let err = execute_deterministic_action(
        host,
        "git_push",
        &json!({}),
        &fx.push_input(),
        false,
        &HashMap::new(),
        None,
    )
    .unwrap_err();
    has!(err.to_string(), "git_push"; "transport 'https' not allowed");
    let refused = listener.accept().unwrap_err().kind();
    assert_eq!(refused, std::io::ErrorKind::WouldBlock);
}

fn fixture_push_guard_checks_all_effective_push_urls(sandbox: &Path) {
    let fx = Fixture::new(sandbox);
    let remote = fx.forge.join("remote.git");
    for case in ["second_pushurl", "rewrite"] {
        if case == "second_pushurl" {
            for url in [path_str(&remote), "https://fixture.invalid/remote.git"] {
                fx.git(&["config", "--add", "remote.origin.pushurl", url]);
            }
        } else {
            fx.git(&["config", "--unset-all", "remote.origin.pushurl"]);
            let rewrite = "url.https://fixture.invalid/.pushInsteadOf";
            fx.git(&["config", rewrite, path_str(&remote)]);
        }
        let refusal = fixture_push_refusal(&fx);
        let refused = refusal.starts_with("refusing fixture push to non-local origin");
        assert!(refused, "{case}");
        assert_eq!(fx.remote_tip(BRANCH), fx.candidate);
    }
}

/// A lease and publication must follow the effective destination, including a
/// composed rewrite whose decoy already holds the candidate [ORB-17686].
#[allow(
    clippy::print_stderr,
    reason = "isolated row log reads the scenario name from stderr on destination failure"
)]
fn assert_effective_push_destination(sandbox: &Path, case: &str) {
    eprintln!("scenario: effective push destination {case}");
    let (fx, host) = fx_host(sandbox);
    let (push_r, fetch_r) = (fx.bare_repo("push.git"), fx.forge.join("remote.git"));
    assert_eq!(fx.remote_tip(BRANCH), fx.candidate, "{case}");
    assert_eq!(bare_tip(&push_r, BRANCH), None, "{case}");
    if case == "composed" {
        let decoy = fx.bare_repo("decoy.git");
        fx.git(&["push", path_str(&decoy), BRANCH]);
        let decoy_tip = bare_tip(&decoy, BRANCH);
        assert_eq!(decoy_tip.as_deref(), Some(fx.candidate.as_str()));
        let spec = format!("{BASE}:refs/heads/{BRANCH}");
        fx.git(&["push", path_str(&push_r), &spec]);
        let key = format!("url.{}.insteadOf", path_str(&decoy));
        fx.git(&["config", &key, path_str(&push_r)]);
    }
    if case == "pushurl" {
        fx.git(&["config", "remote.origin.pushurl", path_str(&push_r)]);
    } else {
        let key = format!("url.{}.pushInsteadOf", path_str(&push_r));
        fx.git(&["config", &key, path_str(&fetch_r)]);
    }
    if case == "composed" {
        let got = fx.git(&["remote", "get-url", "--push", "--all", "origin"]);
        assert_eq!(got, path_str(&push_r));
    }
    let lease_in = json!({
        "workspace_path": fx.repo, "branch": BRANCH, "lease_remote_sha": fx.candidate,
    });
    has!(push_err(&host, &lease_in), case; "push_lease_lost");
    let before = (case == "composed").then_some(fx.base_sha.as_str());
    assert_eq!(bare_tip(&push_r, BRANCH).as_deref(), before, "{case}");
    let expected = if case == "composed" {
        "performed_fast_forward"
    } else {
        "performed_create"
    };
    fields!(push_ok(&host, &fx.push_input()), case; "decision" => expected);
    let pushed = bare_tip(&push_r, BRANCH);
    assert_eq!(pushed.as_deref(), Some(fx.candidate.as_str()), "{case}");
    fields!(push_ok(&host, &fx.push_input()), case; "decision" => "reused_current");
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
    let (fx, host) = fx_host(sandbox);
    let (first, second) = (fx.bare_repo("push-one.git"), fx.bare_repo("push-two.git"));
    for remote in [&first, &second] {
        fx.git(&["config", "--add", "remote.origin.pushurl", path_str(remote)]);
    }
    has!(push_err(&host, &fx.push_input()), "multi-push"; "distinct effective push URLs");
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
        let input = json!({"workspace_path": workspace, "branch": BRANCH});
        has!(push_err(&host, &input), case; "is this same repository", "push URL");
    }
}

/// ORB-14717: a silent origin must not turn reviewed work into a candidate failure. Only a cached ref sharing ancestry can complete the handoff.
fn claimed_handoff_fetch_timeout_uses_only_a_related_cached_base(sandbox: &Path) {
    for cache in ["related", "missing", "unrelated"] {
        let (fx, host) = fx_host(sandbox);
        install_upload_pack(&fx, "silent-upload-pack", "#!/bin/sh\nexec sleep 30\n");
        let mut input = claim_handoff_in(&fx, &host, "remote");
        input["base_sha"] = json!(fx.base_sha);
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
            fields!(handed, cache; "handed_off" => true, "base" => fx.base_sha.as_str());
            assert_eq!(handed["candidate"], fx.candidate, "{cache}");
            assert_eq!(locked(&host.handoffs).len(), 1);
        } else {
            let err = handoff.unwrap_err().to_string();
            has!(err, cache; "timed out after 1ms");
            let transient = Some(ClaimFailureClass::Transient);
            assert_eq!(claim_class(&err), transient, "{cache}: {err}");
            assert!(host.handoffs().is_empty());
        }
        assert_eq!(fx.head(), fx.candidate, "the candidate stays intact");
    }
}

/// ORB-14717: a deleted remote base must refuse even with a usable cached ref. It says something different from an unavailable network.
fn claimed_handoff_missing_remote_ref_never_uses_the_cached_base(
    fx: &Fixture,
    host: &DeliveryHost,
) {
    let input = claim_handoff_in(fx, host, "remote");
    fx.remote_git(&["update-ref", "-d", &format!("refs/heads/{BASE}")]);
    let err = action_err(host, "claim_handoff", &input).to_string();
    has!(err, "missing-ref"; "couldn't find remote ref");
    assert!(claim_class(&err).is_none() && host.handoffs().is_empty());
}

fn remote_base_transport_retries_preserve_access_refusals(sandbox: &Path) {
    for (diag, recovery, attempts, transient) in rows_by_name! {
        "Connection reset by peer" => (true, 2, false);
        "Could not resolve hostname fixture.invalid" => (false, 3, true);
        "Connection reset by peer" => (false, 3, true);
        "Permission denied (publickey). Connection closed" => (false, 1, false);
        "Authentication failed. Connection reset by peer" => (false, 1, false)
    } {
        let (fx, host) = fx_host(sandbox);
        let count = fx._root.path().join("fetch-attempts");
        fs::write(&count, "0").unwrap();
        let body = format!(
            "#!/bin/sh\nn=$(cat '{0}')\nn=$((n + 1))\necho $n > '{0}'\n\
             if [ '{recovery}' = true ] && [ $n -gt 1 ]; then exec git-upload-pack '{1}'; fi\n\
             echo '{diag}' >&2\nexit 1\n",
            count.display(),
            fx.forge.join("remote.git").display(),
        );
        install_upload_pack(&fx, "upload-pack", &body);
        if !transient && !recovery {
            let input = claim_handoff_in(&fx, &host, "remote");
            let err = action_err(&host, "claim_handoff", &input).to_string();
            has!(err, diag; diag);
            assert!(claim_class(&err).is_none() && host.handoffs().is_empty());
        } else {
            let env = orbit_common::Env::capture();
            let fetched = orbit_engine::fetch_remote_base(&env, &fx.repo, BASE);
            if recovery {
                fetched.unwrap();
            } else {
                let err = fetched.unwrap_err().to_string();
                has!(err, diag; diag);
                let transient = Some(ClaimFailureClass::Transient);
                assert_eq!(claim_class(&err), transient, "{err}");
            }
        }
        let ran: usize = fs::read_to_string(&count).unwrap().trim().parse().unwrap();
        assert_eq!(ran, attempts, "{diag}");
    }
}

container_groups! {
    validation_environment_contracts => [
        missing_required_validation_tool_reports_its_search_path,
        validation_from_a_minimal_launcher_path_uses_the_login_shell_toolchain,
        a_missing_validation_tool_is_an_environment_failure,
    ],
    empty_validation_and_handoff_contracts => [
        @fx required_validation_without_commands_is_a_no_op,
        @fx claimed_validation_without_commands_is_a_recorded_no_op,
        @fx claimed_handoff_carries_before_pr_evidence_only_for_its_candidate,
        claimed_handoff_without_logs_is_refused_when_commands_are_required,
    ],
    failure_handoff_contracts => [
        a_failure_handoff_releases_the_run_s_review_attempts_even_for_a_bundle,
        @fx a_reviewer_timeout_preserves_its_candidate_and_requeues_without_blocking,
        an_external_evidence_handoff_holds_while_a_substantive_rejection_blocks,
        @fx an_admission_refusal_for_held_evidence_stays_held_not_escalated,
        @fx a_worktree_step_failure_ends_the_failure_hook_as_no_candidate,
        @fx a_failure_before_the_worktree_checkpoint_releases_reviews_and_a_later_gap_is_refused,
    ],
}

test_groups! {
    pr_body_and_promotion_contracts => [
        @fx pr_promote_records_the_pull_request_page_with_its_number,
        pr_open_appends_the_review_fixes_section_to_the_published_body,
    ],
    metadata_lag_pins_and_repair => [
        previous_published_head_metadata_lag_keeps_exact_delivery_and_review_pins,
        @open previous_published_head_metadata_lag_after_in_run_conflict_repair,
    ],
    pr_open_branch_identity => [
        @fx pr_open_accepts_a_fresh_stacked_base_at_the_landing_tip,
        pr_open_refuses_a_stacked_base_already_merged_into_the_landing_branch,
        pr_open_judges_a_stacked_repair_by_its_own_marker_not_its_fixes_quote,
        pr_open_refuses_a_head_or_base_other_than_the_reviewed_candidate,
    ],
    pr_create_retry_contracts => [
        @fx conflict_handoff_keeps_structured_conflict_details,
        typed_conflict_paths_survive_an_aborted_rebase_without_unmerged_entries,
        failure_comments_keep_diagnostics_in_the_run,
        pr_open_permanent_create_failures_never_retry_or_look_up_again,
        pr_open_recovers_a_transient_create_and_reuses_an_ambiguously_created_pr,
        @fx pr_open_stops_transient_creation_at_the_attempt_ceiling_in_the_create_phase,
        pr_open_refuses_a_reused_pr_targeting_another_base,
        @fx a_failure_handoff_refuses_a_reused_pr_targeting_another_base,
    ],
    pr_lookup_retry_contracts => [
        pr_open_retries_http_499_pr_views_and_stops_at_the_existing_attempt_ceiling,
        pr_lookup_retry_classification_preserves_refusals_and_nonmatching_tokens,
    ],
    pr_number_and_push_transports => [
        pr_open_preserves_provider_number_representations,
        fixture_push_guard_checks_all_effective_push_urls,
        @fx fixture_push_refuses_non_file_transports_without_network,
    ],
    git_push_effective_destination_contracts => [
        git_push_publishes_to_effective_push_destination_not_fetch_remote,
        git_push_probes_composed_rewrite_destination_not_its_rewrite,
        git_push_refuses_self_pointing_effective_push_url,
    ],
    base_race_fresh_gates => [
        a_base_modified_merge_refusal_retries_the_same_candidate_on_fresh_evidence,
        a_base_race_refresh_refuses_unmet_gates_without_another_merge,
    ],
    base_race_candidate_identity => [
        a_base_race_refresh_refuses_a_changed_candidate_without_another_merge,
        an_already_merged_refresh_reconciles_without_another_merge_request,
    ],
    merge_refusal_bounds => [
        other_merge_refusals_fail_on_the_first_request,
        repeated_base_races_stop_at_the_attempt_ceiling_within_the_wait_budget,
    ],
    recovered_base_advances => [
        @open conflicting_base_advances_after_recovery_are_chased_until_the_bound,
        @open a_recovered_completion_rebase_follows_a_clean_base_advance_and_lands,
    ],
    review_checks_and_delivery => [
        a_failed_or_blocked_check_never_merges_and_the_task_stays_in_review,
        @fx passing_checks_merge_the_reviewed_candidate_and_record_its_delivery,
        required_checks_the_head_has_not_reported_are_awaited_before_completion,
        blocked_completion_reports_only_measured_ancestry_without_stale_ci_provenance,
        a_running_non_required_check_stops_blocked_completion_without_auto_merge,
    ],
    review_fix_revalidation => [
        a_before_landing_fix_lands_under_its_lease_and_an_unreviewed_head_never_merges,
        @fx a_failed_review_revalidation_rejects_and_preserves_both_commits,
        a_red_base_during_pr_revalidation_holds_the_task,
    ],
    review_repair_leases => [
        a_merged_lease_preserves_the_review_repair_and_any_other_move_loses_the_lease,
        @open a_conflicting_reviewed_pr_is_rebased_for_re_review_then_completes,
    ],
    claimed_validation_failures => [
        @fx identityless_diagnostics_hold_only_for_matching_completed_runs,
        a_claimed_candidate_on_a_red_base_fails_typed_with_both_logs,
        a_claimed_candidate_that_cannot_reach_the_network_fails_transient,
        a_required_command_red_on_the_base_holds_the_task_without_a_pr,
    ],
    claimed_publication_and_merge_pins => [
        @fx_sb a_pr_claim_validates_before_publication_and_pins_after_it,
        @batch active_linear_history_blocks_merge_only_repositories,
        @fx private_vcs_reads_reject_unsafe_selectors_and_incomplete_answers,
        @batch a_pr_merge_batch_lands_the_checked_head_at_its_pin,
        @batch a_pr_merge_batch_waits_for_the_required_check_gate,
        @batch a_pr_merge_batch_refuses_a_head_that_moved_after_its_freshness_check,
        a_pr_merge_batch_tells_a_lost_base_read_from_a_changed_base,
        @batch a_pr_merge_batch_records_the_unmet_hold_beside_an_owed_criterion,
    ],
    supervisor_and_truncated_failures => [
        supervisor_stops_are_environment_failures_and_never_poison_the_base_cache,
        a_failure_only_the_truncated_middle_names_still_requires_candidate_repair,
    ],
    network_retry_and_cached_base => [
        @fx_sb a_network_flake_is_rerun_before_the_candidate_is_judged,
        @fx network_inconclusive_candidate_with_stopped_base_reports_environment,
        remote_base_transport_retries_preserve_access_refusals,
        claimed_handoff_fetch_timeout_uses_only_a_related_cached_base,
        @fx claimed_handoff_missing_remote_ref_never_uses_the_cached_base,
    ],
    linux_deferral_contracts => [
        @gate a_claimed_leaf_replays_its_implementers_deferral_before_publication,
        a_deferral_that_is_not_the_sanctioned_case_fails_the_implement_step,
        @gate a_documented_bubblewrap_deferral_is_accepted_and_replayed_before_delivery,
    ],
    macos_deferral_contracts => [
        @gate a_documented_seatbelt_deferral_is_accepted_and_replayed_before_publication,
        @gate a_macos_claimed_leafs_ps_denied_deferral_is_replayed_before_publication,
        @gate a_seatbelt_and_ps_denied_deferral_is_replayed_like_a_single_sandboxs,
        @fx a_required_pass_that_deferred_a_sandbox_path_is_an_environment_failure,
    ],
}

row_groups! { pull_ref_refusal_rows;
    pull_ref_identity_refusals => [
        "pull_ref_third", "pull_ref_third_after_old", "branch_missing",
        "branch_at_previous", "previous_unknown", "previous_empty"
    ],
}

row_groups! { claimed_known_red_rows;
    claimed_known_red_equal_and_subset => ["equal", "subset"],
}

row_groups! { test known_red_coverage_rows;
    known_red_sandbox_notices => ["bubblewrap", "seatbelt", "deferred", "skip", "skipping-colon"],
    known_red_dropped_notices => [
        "skipping-space", "raw-refusal", "dropped-deferral", "dropped-skip"
    ],
    known_red_replay_coverage => [
        "replay-with-notice", "replay-zero-tests", "replay-missing-count",
        "replay-missing-tool", "replay-executed"
    ],
}

row_groups! { test pull_ref_refusal_rows;
    pull_ref_wait_and_review_refusals => [
        "previous_is_candidate", "persistent", "persistent_after_metadata",
        "time_cap", "review_mismatch", "ls_remote_fails"
    ],
}

row_groups! { test claimed_known_red_rows;
    claimed_known_red_superset_and_disjoint => ["shared-plus-new", "disjoint-six-vs-one"],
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
fn validation_repairs_and_logs() {
    isolated("validation_repairs_and_logs", |sandbox| {
        run_rows(
            sandbox,
            &scenario_rows![
                @fx_sb required_validation_bounds_diagnostics_and_retains_candidate_and_base_logs,
                @fx a_failing_guard_without_a_test_identity_names_the_output_tail_in_the_step_error,
                a_failing_guard_quoting_control_plane_markers_stays_a_candidate_failure,
                @fx required_validation_refuses_a_failing_candidate_until_a_committed_repair_passes,
                @fx_sb required_validation_cleans_its_python_cache_with_readonly_trash,
                required_validation_retains_reported_evidence_after_scratch_lifetime,
                @fx printed_supervisor_notes_remain_candidate_failures_on_both_streams,
            ],
        );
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
