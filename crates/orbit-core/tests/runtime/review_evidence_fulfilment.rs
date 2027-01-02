//! A Linux owner fulfils a review held only for Linux CodeQL evidence: the
//! clock tick dispatches one run, which runs the named command at the held
//! commit and attaches its result and log, or refuses with a typed reason.
//!
//! The candidate carries a stub `scripts/codeql-rust-local.sh` that speaks
//! the real script's output contract and records each run's `HEAD` and
//! arguments in its captured output.
//!
//! A review whose sandbox-gated test only deferred its confined path holds
//! for a Linux `host_sandbox_test` the same way [ORB-14334]. The owner's
//! validation PATH leads with a stand-in `cargo` that runs the candidate's
//! `tests/host/<target>.sh`, so what a run proves is whatever that probe does.
#![cfg(target_os = "linux")]

mod owner_question;

use chrono::Utc;
use orbit_common::security::release::sha256_hex;
use orbit_core::app::review::{EVIDENCE_FULFILMENT_AUDIT, REVIEW_EVIDENCE_FULFILMENT_JOB};
use orbit_core::app::task;
use orbit_engine::RunLifecycle;
use orbit_engine::execute_deterministic_action;
use orbit_store::maintenance::task_registry::{TaskRegistryStore, task_registry_path};
use orbit_types::task::{
    ArtifactManifestV2, TASK_ARTIFACT_MANIFEST_FILE_NAME, TaskDecision, TaskHistoryEntry,
    TaskStatus,
};
use orbit_types::telemetry::AuditEventStatus;
use orbit_types::workflow::{
    EvidenceHostOs, HeldReviewEvidenceDecision, HeldReviewEvidenceOutcome, JobRunState,
    REVIEW_EVIDENCE_HOLD_ARTIFACT, REVIEW_GATE_ARTIFACT, ReviewEvidenceHold, ReviewEvidenceKind,
    ReviewExternalEvidence, ValidationOutcome,
};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use super::review_continuation::run_review_pipeline;
use super::review_gate_audit::Fixture;

mod attempts;
mod bounded_findings;
mod package_wide;
mod stale_findings;

const CODEQL: &str = "scripts/codeql-rust-local.sh --ram 16384 codeql/rust-queries:codeql-suites/rust-security-extended.qls";

const EVIDENCE: &str = "evidence/codeql-rust-linux.json";

const EVIDENCE_LOG: &str = "evidence/codeql-rust-linux.log.json";

const SHIPPED_JOB: &str =
    include_str!("../../assets/jobs/review_evidence_fulfilment_pipeline.yaml");

const SHIPPED_ACTIVITY: &str = include_str!("../../assets/activities/fulfil_review_evidence.yaml");

/// Far more free space than any test host has.
const UNREACHABLE_MIB: u64 = 1 << 40;

/// Seed an existing system hold in the isolated fixture's persisted bundle.
/// These cases model legacy/corrupt stored bytes; operator and agent task
/// updates must no longer be able to rewrite the gate's authority records.
fn seed_persisted_hold(fixture: &Fixture, hold: &ReviewEvidenceHold) {
    seed_runtime_hold(&fixture.runtime, &fixture.task_id, hold);
}

fn seed_runtime_hold(runtime: &orbit_core::runtime::Run, task_id: &str, hold: &ReviewEvidenceHold) {
    let registry =
        TaskRegistryStore::open(&task_registry_path(&runtime.base().global_root())).unwrap();
    let bundle = registry
        .canonical_task_bundle_path(&runtime.base().workspace_id().unwrap(), task_id)
        .unwrap();
    let manifest_path = bundle
        .join("artifacts")
        .join(TASK_ARTIFACT_MANIFEST_FILE_NAME);
    let mut manifest: ArtifactManifestV2 =
        serde_yaml::from_slice(&std::fs::read(&manifest_path).unwrap()).unwrap();
    let file = manifest
        .files
        .iter_mut()
        .find(|file| file.path == REVIEW_EVIDENCE_HOLD_ARTIFACT)
        .unwrap();
    let content = serde_json::to_vec(hold).unwrap();
    file.sha256 = sha256_hex(&content);
    file.blob = format!("files/fixture-hold-{}.json", file.sha256);
    file.size_bytes = content.len() as u64;
    std::fs::write(bundle.join("artifacts").join(&file.blob), content).unwrap();
    std::fs::write(manifest_path, serde_yaml::to_string(&manifest).unwrap()).unwrap();
}

/// How the stub behaves once it has recorded its run.
#[derive(Clone, Copy)]
enum Stub {
    /// Complete analysis, no results.
    Clean,
    /// The real script's refusal of an extraction that skipped analysis.
    Incomplete,
    /// Complete analysis with two results: one with a data flow, one without.
    Findings,
}

fn stub_script(stub: Stub) -> String {
    let outcome = match stub {
        Stub::Clean => {
            r#"printf '{"runs":[{"tool":{"driver":{"name":"CodeQL"}},"results":[]}]}' >"$run_dir/results.sarif"
echo "codeql-rust-local: analysis completed; inspect rule and affected locations in $run_dir/results.sarif""#
        }
        Stub::Incomplete => {
            r#"echo "codeql-rust-local: incomplete Rust extraction (prepared Rust 1.97.0 with rust-src); semantic analysis must not be skipped" >&2
exit 1"#
        }
        Stub::Findings => {
            r#"cat >"$run_dir/results.sarif" <<'SARIF'
{"runs":[{"results":[
 {"ruleId":"rust/cleartext-logging","message":{"text":"This logs sensitive data."},
  "locations":[{"physicalLocation":{"artifactLocation":{"uri":"src/lease.rs"},"region":{"startLine":42}}}],
  "codeFlows":[{"threadFlows":[{"locations":[
   {"location":{"physicalLocation":{"artifactLocation":{"uri":"src/token.rs"},"region":{"startLine":7}},"message":{"text":"token"}}},
   {"location":{"physicalLocation":{"artifactLocation":{"uri":"src/lease.rs"},"region":{"startLine":42}},"message":{"text":"info!(...)"}}}]}]}]},
 {"ruleId":"rust/hard-coded-cryptographic-value","message":{"text":"A hard-coded key."},
  "locations":[{"physicalLocation":{"artifactLocation":{"uri":"src/key.rs"},"region":{"startLine":3}}}]}]}]}
SARIF
echo "codeql-rust-local: analysis completed; inspect rule and affected locations in $run_dir/results.sarif""#
        }
    };
    format!(
        r#"#!/usr/bin/env bash
set -euo pipefail
head="$(git rev-parse HEAD)"
echo "ORBIT_CODEQL_STUB_RUN: $head $*"
run_dir="$(mktemp -d "${{ORBIT_SCRATCH_DIR:?}}/codeql-rust-local.XXXXXX")"
echo "codeql-rust-local: run directory: $run_dir" >&2
{outcome}
"#
    )
}

pub(super) fn git(fixture: &Fixture, args: &[&str]) -> String {
    let mut command = crate::git_test_support::command();
    let output = command
        .args(args)
        .current_dir(&fixture.repo)
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap().trim().to_string()
}

/// A task whose before-PR review settled into an evidence hold naming one
/// `codeql` run of `command`, on a candidate that carries the stub. The
/// workspace branch then moves past the held commit, so only a checkout of
/// the held commit runs the held stub.
fn held(stub: Stub, command: &str) -> (Fixture, ReviewEvidenceHold) {
    let mut fixture = Fixture::new_with_required_commands(&[command]);
    install_substitute_worker(&mut fixture);
    let script = fixture.repo.join("scripts/codeql-rust-local.sh");
    std::fs::create_dir_all(script.parent().unwrap()).unwrap();
    std::fs::write(&script, stub_script(stub)).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    git(&fixture, &["add", "scripts"]);
    git(&fixture, &["commit", "-q", "-m", "stub codeql"]);
    fixture.admit();
    fixture.put_report(&json!({
        "schema_version": 1, "attempt_id": fixture.input["admission"]["attempt_id"],
        "verdict": "incomplete", "summary": "Reviewed on macOS; the Linux CodeQL run is owed.",
        "findings": [],
        "validation": [
            {"id": "V1", "command": "fixture check", "outcome": "passed", "role": "required"},
            {"id": "V2", "command": command, "outcome": "not_run", "role": "required"},
        ],
        "external_evidence": [{
            "kind": "codeql", "name": "Rust CodeQL (Linux)", "command": command, "artifact": EVIDENCE,
        }],
        "escalation": "A Linux CodeQL run is owed",
    }));
    run_review_pipeline(&fixture);
    let hold: ReviewEvidenceHold = serde_json::from_slice(
        &task::get_task_artifact(
            fixture.runtime.stored(),
            &fixture.task_id,
            REVIEW_EVIDENCE_HOLD_ARTIFACT,
        )
        .unwrap()
        .expect("the review settled into an evidence hold")
        .content,
    )
    .unwrap();
    std::fs::write(fixture.repo.join("candidate.txt"), "later\n").unwrap();
    git(&fixture, &["commit", "-q", "-am", "moved on"]);
    assert_ne!(git(&fixture, &["rev-parse", "HEAD"]), hold.candidate.commit);
    (fixture, hold)
}

/// A dispatched run's substitute worker stays alive until the test has run
/// the step in process, and is owned so teardown releases and reaps it before
/// the fixture root is removed, on success and on unwind.
pub(super) fn install_substitute_worker(fixture: &mut Fixture) {
    let marker = fixture._root.path().join("ran-{run_id}");
    fixture.own_substitute_workers(&marker);
}

/// The shipped job, with the free space its tick and step require replaced.
pub(super) fn configure_job(fixture: &Fixture, tick_mib: u64, step_mib: Option<u64>) {
    let mut job: serde_yaml::Value = serde_yaml::from_str(SHIPPED_JOB).unwrap();
    job["spec"]["default_input"]["min_free_mib"] = serde_yaml::Value::Number(tick_mib.into());
    if let Some(step_mib) = step_mib {
        let steps = job["spec"]["steps"]
            .as_sequence_mut()
            .expect("the shipped workflow has steps");
        let fulfil = steps
            .iter_mut()
            .find(|step| step["id"].as_str() == Some("fulfil"))
            .expect("the shipped workflow has a fulfil step");
        fulfil["default_input"]["min_free_mib"] = serde_yaml::Value::Number(step_mib.into());
    }
    // Shipped names resolve from the fixture's global catalog.
    let resources = fixture.runtime.base().paths().global_dir.join("resources");
    let activities = resources.join("activities");
    std::fs::create_dir_all(&activities).unwrap();
    std::fs::write(
        activities.join("fulfil_review_evidence.yaml"),
        SHIPPED_ACTIVITY,
    )
    .unwrap();
    let jobs = &resources.join("jobs");
    std::fs::create_dir_all(jobs).unwrap();
    std::fs::write(
        jobs.join(format!("{REVIEW_EVIDENCE_FULFILMENT_JOB}.yaml")),
        serde_yaml::to_string(&job).unwrap(),
    )
    .unwrap();
}

/// Run a dispatched run's worker in process, then release its substitute.
pub(super) fn execute(fixture: &Fixture, run_id: &str) {
    let executed = orbit_core::app::run::execute_pipeline_run_worker(&fixture.runtime, run_id);
    std::fs::write(fixture._root.path().join(format!("ran-{run_id}")), "").unwrap();
    executed.unwrap();
}

/// Dispatch through the tick, then run the dispatched worker in process.
pub(super) fn fulfil_once(fixture: &Fixture) -> (String, Value) {
    let tick =
        orbit_core::app::review::run_review_evidence_fulfilment_tick(&fixture.runtime, Utc::now())
            .unwrap();
    assert_eq!(tick.dispatched.len(), 1, "{tick:?}");
    let (task_id, run_id) = tick.dispatched[0].clone();
    assert_eq!(task_id, fixture.task_id);
    execute(fixture, &run_id);
    let state = orbit_core::app::run::read_run_state(fixture.runtime.stored(), &run_id)
        .unwrap()
        .unwrap();
    (run_id, state.pipeline["fulfil"].clone())
}

fn stub_runs(fixture: &Fixture) -> Vec<String> {
    artifact(fixture, EVIDENCE_LOG)
        .and_then(|log| log["stdout"].as_str().map(str::to_string))
        .into_iter()
        .flat_map(|stdout| {
            stdout
                .lines()
                .filter_map(|line| line.strip_prefix("ORBIT_CODEQL_STUB_RUN: "))
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .collect()
}

pub(super) fn artifact(fixture: &Fixture, path: &str) -> Option<Value> {
    task::get_task_artifact(fixture.runtime.stored(), &fixture.task_id, path)
        .unwrap()
        .map(|artifact| serde_json::from_slice(&artifact.content).unwrap())
}

fn audit_rows(fixture: &Fixture) -> Vec<(AuditEventStatus, Value)> {
    orbit_core::app::audit::list_audit_events(
        fixture.runtime.stored(),
        None,
        Some(EVIDENCE_FULFILMENT_AUDIT.into()),
        None,
        None,
        100,
    )
    .unwrap()
    .into_iter()
    .map(|row| {
        (
            row.status,
            serde_json::from_str(row.arguments_json.as_deref().unwrap()).unwrap(),
        )
    })
    .collect()
}

/// The event of the task's latest delivery decision: a status change, or a
/// review decision that keeps the status.
pub(super) fn latest_decision(fixture: &Fixture) -> String {
    latest_decision_entry(fixture).event
}

fn latest_decision_entry(fixture: &Fixture) -> TaskHistoryEntry {
    task::get_task_history(fixture.runtime.stored(), &fixture.task_id)
        .unwrap()
        .into_iter()
        .rev()
        .find(|entry| entry.to_status.is_some() || entry.event.starts_with("review_"))
        .unwrap()
}

/// The latest decision released `hold`'s run with `outcome`, typed.
#[track_caller]
fn assert_releases_held_run(
    fixture: &Fixture,
    hold: &ReviewEvidenceHold,
    outcome: HeldReviewEvidenceOutcome,
) {
    assert_eq!(
        latest_decision_entry(fixture).decision,
        Some(TaskDecision::HeldReviewEvidence(
            HeldReviewEvidenceDecision {
                outcome,
                held_run_id: hold.run_id.clone(),
            }
        ))
    );
}

fn assert_still_held(fixture: &Fixture, why: &str) {
    assert_held_without(fixture, EVIDENCE, why);
}

/// The task still waits on its hold and `evidence` was never accepted.
fn assert_held_without(fixture: &Fixture, evidence: &str, why: &str) {
    let task = task::get_task(fixture.runtime.stored(), &fixture.task_id).unwrap();
    assert_eq!(task.status, TaskStatus::InProgress, "{why}");
    assert_eq!(
        latest_decision(fixture),
        "review_awaiting_evidence",
        "{why}"
    );
    assert!(
        artifact(fixture, evidence).is_none(),
        "{why}: nothing is accepted"
    );
}

fn a_held_codeql_check_runs_at_the_held_commit_and_its_result_requeues_review() {
    let (fixture, mut hold) = held(Stub::Clean, CODEQL);
    configure_job(&fixture, 1, None);
    // A benign legacy spelling must write the same canonical evidence/log
    // pair as a new hold; suffix derivation must follow normalization.
    hold.requirements[0].artifact = " evidence//./codeql-rust-linux.json/ ".into();
    seed_persisted_hold(&fixture, &hold);

    let probe = orbit_exec::probe_bwrap();
    if !probe.available {
        orbit_exec::report_bwrap_deferral(
            "a_held_codeql_check_runs_at_the_held_commit_and_its_result_requeues_review",
            &probe.detail,
        );
        let deferred = orbit_core::app::review::run_review_evidence_fulfilment_tick(
            &fixture.runtime,
            Utc::now(),
        )
        .unwrap();
        assert!(deferred.dispatched.is_empty(), "{deferred:?}");
        assert!(
            deferred
                .skipped
                .as_deref()
                .is_some_and(|reason| reason.contains("Bubblewrap")),
            "the owner must defer until Bubblewrap namespaces work: {deferred:?}"
        );
        assert_still_held(&fixture, "sandbox unavailable");
        return;
    }

    let tick =
        orbit_core::app::review::run_review_evidence_fulfilment_tick(&fixture.runtime, Utc::now())
            .unwrap();
    assert_eq!(tick.dispatched.len(), 1, "{tick:?}");
    let run_id = tick.dispatched[0].1.clone();
    let busy =
        orbit_core::app::review::run_review_evidence_fulfilment_tick(&fixture.runtime, Utc::now())
            .unwrap();
    assert!(
        busy.dispatched.is_empty(),
        "one fulfilment runs at a time: {busy:?}"
    );
    execute(&fixture, &run_id);

    assert_eq!(
        orbit_core::app::run::show_job_run(&fixture.runtime, &run_id)
            .unwrap()
            .state,
        JobRunState::Success
    );
    let output = orbit_core::app::run::read_run_state(fixture.runtime.stored(), &run_id)
        .unwrap()
        .unwrap()
        .pipeline["fulfil"]
        .clone();
    assert_eq!(output["fulfilled"], true, "{output}");
    assert_eq!(output["requeued"], true, "{output}");
    assert_eq!(
        stub_runs(&fixture),
        vec![format!(
            "{} --ram 16384 codeql/rust-queries:codeql-suites/rust-security-extended.qls",
            hold.candidate.commit
        )],
        "the named command ran once, at the held commit, without a shell"
    );

    let evidence: ReviewExternalEvidence =
        serde_json::from_value(artifact(&fixture, EVIDENCE).expect("result attached")).unwrap();
    assert_eq!(evidence.attempt_id, hold.attempt_id);
    assert_eq!(evidence.candidate, hold.candidate);
    assert_eq!(evidence.kind, ReviewEvidenceKind::CodeQl);
    assert_eq!(evidence.command, CODEQL);
    assert_eq!(evidence.outcome, ValidationOutcome::Passed);
    assert_eq!(evidence.log_artifact, EVIDENCE_LOG);
    let log = artifact(&fixture, EVIDENCE_LOG).expect("log attached");
    assert_eq!(log["tested_head"], hold.candidate.commit.as_str());
    assert_eq!(log["exit_code"], 0);
    assert_eq!(log["sarif"]["results"], 0);

    let task = task::get_task(fixture.runtime.stored(), &fixture.task_id).unwrap();
    assert_eq!(
        task.status,
        TaskStatus::Backlog,
        "receipt queues a fresh review"
    );
    assert_eq!(latest_decision(&fixture), "review_evidence_received");
    let rows = audit_rows(&fixture);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].0, AuditEventStatus::Success);
    assert_eq!(rows[0].1["outcome"], "fulfilled");
    assert_eq!(rows[0].1["candidate"], hold.candidate.commit.as_str());
    assert!(
        !fixture
            .runtime
            .base()
            .paths()
            .state_dir
            .join("recovery-checkouts")
            .join(format!("{run_id}-evidence"))
            .exists(),
        "the scratch checkout is removed"
    );

    let after =
        orbit_core::app::review::run_review_evidence_fulfilment_tick(&fixture.runtime, Utc::now())
            .unwrap();
    assert!(after.dispatched.is_empty(), "{after:?}");
}

fn an_incomplete_failed_or_unadmitted_run_leaves_the_hold_with_a_typed_reason() {
    let probe = orbit_exec::probe_bwrap();
    if !probe.available {
        orbit_exec::report_bwrap_deferral(
            "an_incomplete_failed_or_unadmitted_run_leaves_the_hold_with_a_typed_reason",
            &probe.detail,
        );
        return;
    }
    let unadmitted = "scripts/codeql-rust-local.sh codeql/rust-queries:x;touch owned";
    for (stub, command, reason, ran) in [
        (Stub::Incomplete, CODEQL, "analysis_incomplete", true),
        (Stub::Clean, unadmitted, "command_not_allowed", false),
    ] {
        let (fixture, hold) = held(stub, command);
        configure_job(&fixture, 1, None);
        let (_, output) = fulfil_once(&fixture);
        assert_eq!(output["fulfilled"], false, "{reason}: {output}");
        assert_eq!(output["reason"], reason, "{output}");
        assert_eq!(output["retryable"], false, "{output}");
        assert_eq!(stub_runs(&fixture).len(), usize::from(ran), "{reason}");
        assert_still_held(&fixture, reason);
        let log = artifact(&fixture, EVIDENCE_LOG).expect("the refused run's log is attached");
        assert_eq!(log["reason"], reason);
        assert_eq!(log["tested_head"], hold.candidate.commit.as_str());
        let rows = audit_rows(&fixture);
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0].0, AuditEventStatus::Failure, "{reason}");
        assert_eq!(rows[0].1["reason"], reason);
        let again = orbit_core::app::review::run_review_evidence_fulfilment_tick(
            &fixture.runtime,
            Utc::now(),
        )
        .unwrap();
        assert!(
            again.dispatched.is_empty(),
            "{reason} needs a new decision, not another run: {again:?}"
        );
    }
}

/// [ORB-18660] A CodeQL run that reports results is no evidence, but it is a
/// verdict on the candidate: the run attaches each result's rule, location
/// and data flow and queues the task to repair the kept candidate from them,
/// instead of leaving it under a hold that only an operator would notice.
fn a_codeql_finding_is_attached_and_routes_the_kept_candidate_to_repair() {
    let probe = orbit_exec::probe_bwrap();
    if !probe.available {
        orbit_exec::report_bwrap_deferral(
            "a_codeql_finding_is_attached_and_routes_the_kept_candidate_to_repair",
            &probe.detail,
        );
        return;
    }
    let (mut fixture, hold) = held(Stub::Findings, CODEQL);
    configure_job(&fixture, 1, None);
    let (run_id, output) = fulfil_once(&fixture);
    assert_eq!(output["fulfilled"], false, "{output}");
    assert_eq!(output["reason"], "findings_reported", "{output}");
    assert_eq!(output["retryable"], false, "{output}");
    assert_eq!(
        output["requeued"], true,
        "ORB-18660: findings route the held candidate to repair: {output}"
    );
    assert!(
        artifact(&fixture, EVIDENCE).is_none(),
        "nothing is accepted"
    );
    let log = artifact(&fixture, EVIDENCE_LOG).expect("the run's log is attached");
    assert_eq!(log["reason"], "findings_reported");
    assert_eq!(log["sarif"]["results"], 2, "{log}");
    assert_eq!(log["findings_artifact"], "review-evidence-findings.json");

    let findings = artifact(&fixture, "review-evidence-findings.json")
        .expect("ORB-18660: the SARIF's results outlive the fulfilment's checkout");
    assert_eq!(findings["hold_run_id"], hold.run_id.as_str());
    assert_eq!(findings["run_id"], run_id.as_str());
    assert_eq!(
        findings["candidate"]["commit"],
        hold.candidate.commit.as_str()
    );
    let located = findings["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|result| {
            (
                result["check"].as_str().unwrap(),
                result["rule"].as_str().unwrap(),
                result["file"].as_str().unwrap(),
                result["line"].as_u64().unwrap(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        located,
        [
            (
                "Rust CodeQL (Linux)",
                "rust/cleartext-logging",
                "src/lease.rs",
                42
            ),
            (
                "Rust CodeQL (Linux)",
                "rust/hard-coded-cryptographic-value",
                "src/key.rs",
                3
            ),
        ],
        "{findings}"
    );
    assert_eq!(
        findings["results"][0]["code_flow"],
        json!([
            {"file": "src/token.rs", "line": 7, "message": "token"},
            {"file": "src/lease.rs", "line": 42, "message": "info!(...)"},
        ]),
        "the data flow runs from source to sink"
    );

    let task = task::get_task(fixture.runtime.stored(), &fixture.task_id).unwrap();
    assert_eq!(task.status, TaskStatus::Backlog, "the hold no longer waits");
    assert_eq!(latest_decision(&fixture), "review_evidence_findings");
    let comments = task::get_task_comments(fixture.runtime.stored(), &fixture.task_id).unwrap();
    assert!(
        comments
            .last()
            .is_some_and(|comment| comment.message.contains("src/lease.rs:42")),
        "the task's comments name each finding: {:?}",
        comments.last()
    );
    let rows = audit_rows(&fixture);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].0, AuditEventStatus::Failure);
    assert_eq!(rows[0].1["requeued"], true);
    let again =
        orbit_core::app::review::run_review_evidence_fulfilment_tick(&fixture.runtime, Utc::now())
            .unwrap();
    assert!(again.dispatched.is_empty(), "{again:?}");

    // The task's next run resumes the held candidate for its implementer,
    // with the findings as the repair's output.
    let next = orbit_core::test_support::EngineHost::new(&fixture.runtime)
        .insert_job_run(
            "task_pr_pipeline",
            1,
            Utc::now(),
            orbit_core::app::run::show_job_run(&fixture.runtime, &hold.run_id)
                .unwrap()
                .input,
            None,
        )
        .unwrap();
    orbit_core::test_support::EngineHost::new(&fixture.runtime)
        .apply_task_automation_update(
            &fixture.task_id,
            orbit_engine::TaskAutomationUpdate {
                status: Some(TaskStatus::InProgress),
                job_run_id: Some(next.run_id.clone()),
                ..Default::default()
            },
        )
        .unwrap();
    fixture.input["job_run_id"] = json!(next.run_id);
    git(&fixture, &["checkout", "--quiet", "--detach", "main"]);
    let base_sha = git(&fixture, &["rev-parse", "HEAD"]);
    let resumed = execute_deterministic_action(
        &orbit_core::test_support::EngineHost::new(&fixture.runtime),
        "candidate_resume",
        &json!({}),
        &json!({
            "job_run_id": next.run_id,
            "task_ids": [fixture.task_id],
            "workspace_path": fixture.input["workspace_path"],
            "base_sha": base_sha,
            "prior_job_run_id": hold.run_id,
        }),
        false,
        &HashMap::new(),
        None,
    )
    .unwrap();
    assert_eq!(resumed["outcome"], "resumed_repaired", "{resumed}");
    assert_eq!(resumed["implement"], true, "the implementer repairs it");
    assert_eq!(resumed["source_sha"], hold.candidate.commit.as_str());
    assert_eq!(resumed["repair"]["trigger"], "review", "{resumed}");
    let repair = resumed["repair"]["output"].as_str().unwrap();
    for named in [
        "rust/cleartext-logging",
        "src/lease.rs:42",
        "src/token.rs:7",
        "rust/hard-coded-cryptographic-value",
        "src/key.rs:3",
    ] {
        assert!(
            repair.contains(named),
            "{named} reaches the implementer: {repair}"
        );
    }
}

fn owner_fulfilment_refuses_reserved_aliases_in_a_persisted_hold_without_overwriting_review() {
    // The owner and report admission use the same evidence_artifact_path
    // guard. The report test covers individual normalization forms; this
    // boundary keeps both protected persisted records and combined spelling.
    for reserved in [REVIEW_GATE_ARTIFACT, REVIEW_EVIDENCE_HOLD_ARTIFACT] {
        let alias = format!(" {reserved}/ ");
        {
            let (fixture, mut hold) = held(Stub::Clean, CODEQL);
            configure_job(&fixture, 1, None);
            // Seed a hostile persisted hold after normal admission. This
            // reaches the owner's guard independently of the report guard.
            hold.requirements[0].artifact = alias.clone();
            seed_persisted_hold(&fixture, &hold);
            let before_gate = task::get_task_artifact(
                fixture.runtime.stored(),
                &fixture.task_id,
                REVIEW_GATE_ARTIFACT,
            )
            .unwrap()
            .unwrap()
            .content;
            let before_hold = task::get_task_artifact(
                fixture.runtime.stored(),
                &fixture.task_id,
                REVIEW_EVIDENCE_HOLD_ARTIFACT,
            )
            .unwrap()
            .unwrap()
            .content;
            // Submit the actual owner workflow directly: the unsafe path
            // must be refused before any sandbox or CodeQL prerequisite.
            // Unlike a tick, this boundary check also runs on Linux hosts
            // where user namespaces are unavailable.
            let run = orbit_core::app::run::submit_pipeline_run(
                &fixture.runtime,
                REVIEW_EVIDENCE_FULFILMENT_JOB,
                json!({
                    "task_id": fixture.task_id,
                    "hold_key": format!("{}:{}", hold.attempt_id, hold.candidate.commit),
                }),
                None,
                Some("system"),
            )
            .unwrap();
            execute(&fixture, &run.run_id);
            let output =
                orbit_core::app::run::read_run_state(fixture.runtime.stored(), &run.run_id)
                    .unwrap()
                    .unwrap()
                    .pipeline["fulfil"]
                    .clone();
            assert_eq!(output["fulfilled"], false, "{alias}: {output}");
            assert_eq!(
                output["reason"], "artifact_not_allowed",
                "{alias}: {output}"
            );
            assert_eq!(
                task::get_task_artifact(
                    fixture.runtime.stored(),
                    &fixture.task_id,
                    REVIEW_GATE_ARTIFACT
                )
                .unwrap()
                .unwrap()
                .content,
                before_gate,
                "ORB-14472: owner evidence must never overwrite the review certificate via {alias}",
            );
            assert_eq!(
                task::get_task_artifact(
                    fixture.runtime.stored(),
                    &fixture.task_id,
                    REVIEW_EVIDENCE_HOLD_ARTIFACT
                )
                .unwrap()
                .unwrap()
                .content,
                before_hold,
                "ORB-14472: owner evidence must never overwrite the hold via {alias}",
            );
            assert!(artifact(&fixture, EVIDENCE).is_none());
            assert!(
                artifact(&fixture, EVIDENCE_LOG).is_none(),
                "unsafe requirement attaches no log"
            );
            assert_still_held(&fixture, &alias);
        }
    }
}

fn owner_fulfilment_refuses_colliding_persisted_paths_before_running() {
    for (first, second) in [
        ("evidence/x.json", "evidence/x.log.json"),
        ("evidence/x", "evidence/x.json"),
    ] {
        let (fixture, mut hold) = held(Stub::Clean, CODEQL);
        configure_job(&fixture, 1, None);
        hold.requirements[0].artifact = first.into();
        let mut other = hold.requirements[0].clone();
        other.artifact = second.into();
        hold.requirements.push(other);
        seed_persisted_hold(&fixture, &hold);
        let run = orbit_core::app::run::submit_pipeline_run(&fixture.runtime,
            REVIEW_EVIDENCE_FULFILMENT_JOB,
            json!({"task_id": fixture.task_id, "hold_key": format!("{}:{}", hold.attempt_id, hold.candidate.commit)}),
            None, Some("system"),
        ).unwrap();
        execute(&fixture, &run.run_id);
        let output = &orbit_core::app::run::read_run_state(fixture.runtime.stored(), &run.run_id)
            .unwrap()
            .unwrap()
            .pipeline["fulfil"];
        assert_eq!(output["reason"], "artifact_not_allowed", "{output}");
        for path in [first, second, "evidence/x.log.json"] {
            assert!(
                artifact(&fixture, path).is_none(),
                "no evidence written at {path}"
            );
        }
        assert_still_held(&fixture, "colliding paths");
    }
}

fn fulfilment_waits_for_disk_and_retries_a_disk_refusal_a_bounded_number_of_times() {
    let probe = orbit_exec::probe_bwrap();
    if !probe.available {
        orbit_exec::report_bwrap_deferral(
            "fulfilment_waits_for_disk_and_retries_a_disk_refusal_a_bounded_number_of_times",
            &probe.detail,
        );
        return;
    }
    let (fixture, _) = held(Stub::Clean, CODEQL);

    configure_job(&fixture, UNREACHABLE_MIB, None);
    let deferred =
        orbit_core::app::review::run_review_evidence_fulfilment_tick(&fixture.runtime, Utc::now())
            .unwrap();
    assert!(deferred.dispatched.is_empty(), "{deferred:?}");
    assert!(deferred.skipped.is_some(), "{deferred:?}");

    // The tick sees room, but the run's own gate does not.
    configure_job(&fixture, 1, Some(UNREACHABLE_MIB));
    for attempt in 1..=3 {
        let (_, output) = fulfil_once(&fixture);
        assert_eq!(
            output["reason"], "disk_insufficient",
            "attempt {attempt}: {output}"
        );
        assert_eq!(output["retryable"], true, "{output}");
    }
    let exhausted =
        orbit_core::app::review::run_review_evidence_fulfilment_tick(&fixture.runtime, Utc::now())
            .unwrap();
    assert!(exhausted.dispatched.is_empty(), "{exhausted:?}");
    assert!(
        stub_runs(&fixture).is_empty(),
        "no run starts short of disk"
    );
    assert_still_held(&fixture, "disk_insufficient");
    let rows = audit_rows(&fixture);
    assert_eq!(rows.len(), 3, "{rows:?}");
    assert!(
        rows.iter()
            .all(|(status, detail)| *status == AuditEventStatus::Failure
                && detail["reason"] == "disk_insufficient"
                && detail["min_free_mib"] == UNREACHABLE_MIB),
        "{rows:?}"
    );
}

pub(super) const HOST_TEST: &str = "cargo test -p orbit-exec --test probe -- probe";

pub(super) const HOST_EVIDENCE: &str = "evidence/host-sandbox-probe.json";

pub(super) const HOST_EVIDENCE_LOG: &str = "evidence/host-sandbox-probe.log.json";

/// What a sandbox-gated test prints inside an agent lane.
pub(super) const LANE_DEFERRAL: &str =
    "DEFERRED: bubblewrap unavailable: probe: bwrap: No permissions to create new namespace";

/// A probe that executes and reports libtest's summary, naming its `HEAD`.
pub(super) const PASSING_PROBE: &str = "set -e\n\
    echo \"ORBIT_HOST_PROBE_RAN $(git rev-parse HEAD)\"\n\
    echo 'test probe ... ok'\n\
    echo 'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out'\n";

/// A task whose reviewer passed `command` only by deferring its confined
/// path, so its before-PR review settled into a hold naming one Linux
/// `host_sandbox_test` run of it. The candidate commits `probe` as the
/// stand-in `cargo`'s target script; the returned directory holds that
/// stand-in. The workspace branch then moves past the held commit.
fn held_host(probe: &str, command: &str) -> (Fixture, ReviewEvidenceHold, tempfile::TempDir) {
    let bin = tempfile::TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let mut fixture = Fixture::new_with_config(
        &[],
        &format!(
            "[workflow.validation_env]\npath = [\"{}\"]\n",
            bin.path().display()
        ),
    );
    // Both test commands from the refusal cases record in one fixture-owned
    // file outside the detached checkout. The record remains after cleanup.
    for (name, script) in [
        (
            "cargo",
            r#"#!/bin/sh
printf '%s\n' "$PWD" >> "${0%/*}/host-invocations"
exec sh "tests/host/$5.sh"
"#,
        ),
        (
            "make",
            r#"#!/bin/sh
printf '%s\n' "$PWD" >> "${0%/*}/host-invocations"
exit 0
"#,
        ),
    ] {
        let command = bin.path().join(name);
        std::fs::write(&command, script).unwrap();
        std::fs::set_permissions(&command, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    install_substitute_worker(&mut fixture);
    let script = fixture.repo.join("tests/host/probe.sh");
    std::fs::create_dir_all(script.parent().unwrap()).unwrap();
    std::fs::write(&script, probe).unwrap();
    git(&fixture, &["add", "tests"]);
    git(&fixture, &["commit", "-q", "-m", "sandbox probe"]);
    fixture.admit();
    fixture.put_report(&json!({
        "schema_version": 1, "attempt_id": fixture.input["admission"]["attempt_id"],
        "verdict": "incomplete",
        "summary": "Checked the change; the sandbox probe deferred inside the lane.",
        "findings": [],
        "validation": [
            {"id": "V1", "command": "fixture check", "outcome": "passed", "role": "required"},
            {"id": "V2", "command": command, "outcome": "passed", "role": "required",
             "deferred": [LANE_DEFERRAL]},
        ],
        "external_evidence": [{
            "kind": "host_sandbox_test", "name": "Sandbox probe", "command": command,
            "artifact": HOST_EVIDENCE, "os": "linux",
        }],
        "escalation": "The sandbox probe needs a host that can create namespaces",
    }));
    run_review_pipeline(&fixture);
    let hold: ReviewEvidenceHold = serde_json::from_slice(
        &task::get_task_artifact(
            fixture.runtime.stored(),
            &fixture.task_id,
            REVIEW_EVIDENCE_HOLD_ARTIFACT,
        )
        .unwrap()
        .expect("a deferred-only pass holds for host evidence instead of passing")
        .content,
    )
    .unwrap();
    assert_eq!(latest_decision(&fixture), "review_awaiting_evidence");
    std::fs::write(fixture.repo.join("candidate.txt"), "later\n").unwrap();
    git(&fixture, &["commit", "-q", "-am", "moved on"]);
    assert_ne!(git(&fixture, &["rev-parse", "HEAD"]), hold.candidate.commit);
    (fixture, hold, bin)
}

fn host_invocation_log(bin: &tempfile::TempDir) -> PathBuf {
    bin.path().join("host-invocations")
}

fn assert_host_invocation_from_removed_checkout(fixture: &Fixture, bin: &tempfile::TempDir) {
    let records = std::fs::read_to_string(host_invocation_log(bin))
        .expect("the fixture-owned invocation signal survives checkout cleanup");
    let mut lines = records.lines();
    let checkout = PathBuf::from(
        lines
            .next()
            .expect("the command records its working directory"),
    );
    assert!(
        lines.next().is_none(),
        "one benign host command ran: {records:?}"
    );
    assert_ne!(
        checkout, fixture.repo,
        "the command ran from its detached checkout"
    );
    assert!(
        !checkout.exists(),
        "the detached checkout was removed while its fixture-owned signal remained: {}",
        checkout.display()
    );
}

/// A Linux owner whose host creates namespaces runs the held sandbox test at
/// the held commit without an operator, attaches its result and log, and
/// requeues review. Where namespaces are unavailable the tick stands down
/// and the hold stays for an owner that can run it.
fn a_held_host_sandbox_test_runs_at_the_held_commit_and_its_result_requeues_review() {
    let (fixture, hold, bin) = held_host(PASSING_PROBE, HOST_TEST);
    configure_job(&fixture, 1, None);
    let probe = orbit_exec::probe_bwrap();
    if !probe.available {
        orbit_exec::report_bwrap_deferral(
            "a_held_host_sandbox_test_runs_at_the_held_commit_and_its_result_requeues_review",
            &probe.detail,
        );
        let deferred = orbit_core::app::review::run_review_evidence_fulfilment_tick(
            &fixture.runtime,
            Utc::now(),
        )
        .unwrap();
        assert!(deferred.dispatched.is_empty(), "{deferred:?}");
        assert!(deferred.skipped.is_some(), "{deferred:?}");
        // Command admission precedes the host gate. Exercise the actual
        // owner pipeline even here: `-- probe` must reach that gate rather
        // than being refused as an argument, without running a host test.
        let run = orbit_core::app::run::submit_pipeline_run(
            &fixture.runtime,
            REVIEW_EVIDENCE_FULFILMENT_JOB,
            json!({
                "task_id": fixture.task_id,
                "hold_key": format!("{}:{}", hold.attempt_id, hold.candidate.commit),
            }),
            None,
            Some("system"),
        )
        .unwrap();
        execute(&fixture, &run.run_id);
        let output = orbit_core::app::run::read_run_state(fixture.runtime.stored(), &run.run_id)
            .unwrap()
            .unwrap()
            .pipeline["fulfil"]
            .clone();
        assert_eq!(output["reason"], "sandbox_unavailable", "{output}");
        assert_held_without(&fixture, HOST_EVIDENCE, "sandbox unavailable");
        return;
    }

    let (run_id, output) = fulfil_once(&fixture);
    assert_eq!(output["fulfilled"], true, "{output}");
    assert_eq!(output["requeued"], true, "{output}");
    assert_host_invocation_from_removed_checkout(&fixture, &bin);
    let evidence: ReviewExternalEvidence =
        serde_json::from_value(artifact(&fixture, HOST_EVIDENCE).expect("result attached"))
            .unwrap();
    assert_eq!(evidence.kind, ReviewEvidenceKind::HostSandboxTest);
    assert_eq!(evidence.os, Some(EvidenceHostOs::Linux));
    assert_eq!(evidence.attempt_id, hold.attempt_id);
    assert_eq!(evidence.candidate, hold.candidate);
    assert_eq!(evidence.command, HOST_TEST);
    assert_eq!(evidence.outcome, ValidationOutcome::Passed);
    assert_eq!(evidence.log_artifact, HOST_EVIDENCE_LOG);
    let log = artifact(&fixture, HOST_EVIDENCE_LOG).expect("log attached");
    assert_eq!(
        log["host_command"],
        "cargo test -p orbit-exec --test probe probe -- --nocapture"
    );
    assert_eq!(log["tests_passed"], 1);
    assert!(
        log["output"]
            .as_str()
            .unwrap()
            .contains(&format!("ORBIT_HOST_PROBE_RAN {}", hold.candidate.commit)),
        "the held commit's probe ran, not the moved branch's: {log}"
    );
    assert_eq!(
        task::get_task(fixture.runtime.stored(), &fixture.task_id)
            .unwrap()
            .status,
        TaskStatus::Backlog,
        "receipt queues a fresh review"
    );
    assert_eq!(latest_decision(&fixture), "review_evidence_received");
    let rows = audit_rows(&fixture);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].0, AuditEventStatus::Success);
    assert_eq!(rows[0].1["commands"], json!([HOST_TEST]));
    assert!(
        !fixture
            .runtime
            .base()
            .paths()
            .state_dir
            .join("recovery-checkouts")
            .join(format!("{run_id}-evidence-target"))
            .exists(),
        "the run's build target is removed"
    );
}

/// The positive control runs only the admitted benign probe directly through
/// the detached-checkout runner, so it does not depend on this host having
/// Bubblewrap namespaces. Its fixture-owned invocation signal is still
/// readable after the runner removes the checkout.
fn a_fixture_owned_host_invocation_signal_survives_checkout_cleanup() {
    let (fixture, hold, bin) = held_host(PASSING_PROBE, HOST_TEST);
    let command = orbit_types::workflow::HostSandboxCommand::admit(HOST_TEST, &[]).unwrap();
    let run = orbit_engine::review_gate::run_host_sandbox_test(
        &orbit_core::test_support::EngineHost::new(&fixture.runtime),
        &fixture.repo,
        &hold.candidate,
        &command,
        "fixture-owned-host-signal-positive-control",
    )
    .unwrap();
    assert_eq!(run.exit_code, Some(0), "{}", run.output);
    assert!(run.judgement.is_ok(), "{}", run.output);
    assert_host_invocation_from_removed_checkout(&fixture, &bin);
}

/// A host run that executed nothing confined, or failed, is no evidence: its
/// log is attached and the hold stays with a typed reason.
fn a_host_sandbox_test_that_skips_or_fails_leaves_the_hold_with_a_typed_reason() {
    let probe = orbit_exec::probe_bwrap();
    if !probe.available {
        orbit_exec::report_bwrap_deferral(
            "a_host_sandbox_test_that_skips_or_fails_leaves_the_hold_with_a_typed_reason",
            &probe.detail,
        );
        return;
    }
    let skipping = "echo 'DEFERRED: bubblewrap unavailable: probe: no namespaces on this host'\n\
        echo 'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out'\n";
    let failing = "echo 'test result: FAILED. 0 passed; 1 failed; 0 ignored'\nexit 101\n";
    for (probe, reason) in [(skipping, "self_skipped"), (failing, "test_failed")] {
        let (fixture, _, _bin) = held_host(probe, HOST_TEST);
        configure_job(&fixture, 1, None);
        let (_, output) = fulfil_once(&fixture);
        assert_eq!(output["fulfilled"], false, "{reason}: {output}");
        assert_eq!(output["reason"], reason, "{output}");
        assert_eq!(output["retryable"], false, "{output}");
        let log = artifact(&fixture, HOST_EVIDENCE_LOG).expect("the refused run's log is attached");
        assert_eq!(log["reason"], reason);
        assert_held_without(&fixture, HOST_EVIDENCE, reason);
    }
}

/// A held host test runs only from its allowlist. A shell metacharacter, any
/// other program and any argument outside `cargo test -p <crate> --test
/// <target> [<filter>]` or `cargo test -p <crate> --lib [<filter>]` are refused
/// with a typed reason before any host
/// gate, so nothing runs even where namespaces are unavailable.
#[test]
fn a_held_host_sandbox_test_outside_its_allowlist_is_refused_without_running() {
    if !super::dispatch_admission::isolated(
        "review_evidence_fulfilment::a_held_host_sandbox_test_outside_its_allowlist_is_refused_without_running",
    ) {
        return;
    }
    // If accidentally run, the candidate probe writes only inside its
    // disposable checkout. The independent invocation signal lives in `bin`.
    let touching = "touch owned\n";
    for (command, reason) in [
        (
            "cargo test -p orbit-exec --test probe;touch owned",
            "shell_metacharacter",
        ),
        ("make probe", "command_not_allowed"),
        (
            "cargo test -p orbit-exec --test probe --release",
            "argument_not_allowed",
        ),
    ] {
        let (fixture, hold, bin) = held_host(touching, command);
        configure_job(&fixture, 1, None);
        // Submit the owner workflow directly: unlike a tick, it reaches
        // admission on a host without namespaces too.
        let run = orbit_core::app::run::submit_pipeline_run(
            &fixture.runtime,
            REVIEW_EVIDENCE_FULFILMENT_JOB,
            json!({
                "task_id": fixture.task_id,
                "hold_key": format!("{}:{}", hold.attempt_id, hold.candidate.commit),
            }),
            None,
            Some("system"),
        )
        .unwrap();
        execute(&fixture, &run.run_id);
        let output = orbit_core::app::run::read_run_state(fixture.runtime.stored(), &run.run_id)
            .unwrap()
            .unwrap()
            .pipeline["fulfil"]
            .clone();
        assert_eq!(output["fulfilled"], false, "{reason}: {output}");
        assert_eq!(output["reason"], reason, "{output}");
        assert_eq!(output["retryable"], false, "{output}");
        let log = artifact(&fixture, HOST_EVIDENCE_LOG).expect("the refusal's log is attached");
        assert_eq!(log["reason"], reason);
        assert!(
            log["host_command"].is_null(),
            "{reason}: no host command was admitted: {log}"
        );
        assert_held_without(&fixture, HOST_EVIDENCE, reason);
        assert!(
            !host_invocation_log(&bin).exists(),
            "{reason}: the refused command left the fixture-owned invocation signal"
        );
        let rows = audit_rows(&fixture);
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0].0, AuditEventStatus::Failure, "{reason}");
        assert_eq!(rows[0].1["reason"], reason);
    }
}

/// Download documented by the shipped orbit-setup reference for the script
/// the built-in fulfilment runs.
const PUBLISHED_CODEQL_SCRIPT: &str = "https://raw.githubusercontent.com/constellation-works/orbit/v0.54.0/scripts/codeql-rust-local.sh";

/// A `codeql` command other than the admitted script is refused before
/// anything runs. The activity output, its log and the task comment name the
/// admitted command and where to obtain the script.
#[test]
fn a_custom_codeql_command_is_refused_with_the_published_script() {
    if !super::dispatch_admission::isolated(
        "review_evidence_fulfilment::a_custom_codeql_command_is_refused_with_the_published_script",
    ) {
        return;
    }
    let command = "scripts/run-analysis.sh";
    let (fixture, hold) = held(Stub::Clean, command);
    configure_job(&fixture, 1, None);
    let run = orbit_core::app::run::submit_pipeline_run(
        &fixture.runtime,
        REVIEW_EVIDENCE_FULFILMENT_JOB,
        json!({
            "task_id": fixture.task_id,
            "hold_key": format!("{}:{}", hold.attempt_id, hold.candidate.commit),
        }),
        None,
        Some("system"),
    )
    .unwrap();
    execute(&fixture, &run.run_id);
    let output = orbit_core::app::run::read_run_state(fixture.runtime.stored(), &run.run_id)
        .unwrap()
        .unwrap()
        .pipeline["fulfil"]
        .clone();
    assert_eq!(output["fulfilled"], false, "{output}");
    assert_eq!(output["reason"], "command_not_allowed", "{output}");
    assert_eq!(output["retryable"], false, "{output}");
    let detail = output["detail"].as_str().unwrap();
    assert_codeql_refusal_contract(detail, command);
    let log = artifact(&fixture, EVIDENCE_LOG).expect("the refusal's log is attached");
    assert_eq!(log["reason"], "command_not_allowed");
    assert_eq!(log["detail"].as_str(), Some(detail));
    assert!(
        stub_runs(&fixture).is_empty(),
        "a refused command never runs: {log}"
    );
    assert_still_held(&fixture, "custom codeql command");
    let comments = task::get_task_comments(fixture.runtime.stored(), &fixture.task_id).unwrap();
    let comment = comments
        .iter()
        .rev()
        .find(|comment| comment.message.contains("command_not_allowed"))
        .expect("the refusal is commented on the task");
    assert!(
        comment.message.contains(PUBLISHED_CODEQL_SCRIPT),
        "the task comment names the published script: {}",
        comment.message
    );
    assert!(
        comment.message.contains(command),
        "the task comment preserves the refused command: {}",
        comment.message
    );
}

/// An admitted `codeql` command whose checked-out script lacks the executable
/// bit (a `curl -o` download committed at 100644) is refused before spawning,
/// naming the missing executable bit and its `chmod +x` remedy, instead of
/// failing opaquely at spawn with `Permission denied`.
#[test]
fn an_admitted_codeql_script_without_the_executable_bit_is_refused_before_spawn() {
    if !super::dispatch_admission::isolated(
        "review_evidence_fulfilment::an_admitted_codeql_script_without_the_executable_bit_is_refused_before_spawn",
    ) {
        return;
    }
    let probe = orbit_exec::probe_bwrap();
    if !probe.available {
        orbit_exec::report_bwrap_deferral(
            "an_admitted_codeql_script_without_the_executable_bit_is_refused_before_spawn",
            &probe.detail,
        );
        return;
    }
    let (fixture, _hold) = held_non_executable(Stub::Clean, CODEQL);
    configure_job(&fixture, 1, None);
    let (_, output) = fulfil_once(&fixture);
    assert_eq!(output["fulfilled"], false, "{output}");
    assert_eq!(output["reason"], "command_failed", "{output}");
    assert_eq!(output["retryable"], false, "{output}");
    let detail = output["detail"].as_str().unwrap();
    assert!(
        detail.contains("not executable"),
        "the refusal names the missing executable bit: {detail}"
    );
    assert!(
        detail.contains("chmod +x"),
        "the refusal states the executable-bit remedy: {detail}"
    );
    assert!(
        detail.contains("100755"),
        "the refusal names the git mode the executable copy is committed as: {detail}"
    );
    let log = artifact(&fixture, EVIDENCE_LOG).expect("the refusal's log is attached");
    assert_eq!(log["reason"], "command_failed");
    assert_eq!(log["detail"].as_str(), Some(detail));
    assert!(
        stub_runs(&fixture).is_empty(),
        "a non-executable script never spawns: {log}"
    );
    assert_still_held(&fixture, "non-executable codeql script");
}

/// The CodeQL sandbox may write its evidence checkout only, so a checkout whose
/// path holds a rule wildcard is refused before anything is created there.
#[test]
fn an_evidence_checkout_must_be_nameable_by_rules() {
    if !super::dispatch_admission::isolated(
        "review_evidence_fulfilment::an_evidence_checkout_must_be_nameable_by_rules",
    ) {
        return;
    }
    let probe = orbit_exec::probe_bwrap();
    if !probe.available {
        orbit_exec::report_bwrap_deferral(
            "an_evidence_checkout_must_be_nameable_by_rules",
            &probe.detail,
        );
        return;
    }
    let (fixture, _hold) = held(Stub::Clean, CODEQL);
    configure_job(&fixture, 1, None);
    let star = fixture._root.path().join("star*");
    std::fs::create_dir(&star).unwrap();
    let checkouts = fixture
        .runtime
        .base()
        .paths()
        .state_dir
        .join("recovery-checkouts");
    std::os::unix::fs::symlink(&star, &checkouts).unwrap();
    let (_, output) = fulfil_once(&fixture);
    assert_eq!(output["fulfilled"], false, "{output}");
    let detail = output["detail"].as_str().unwrap();
    assert!(
        detail.contains("CodeQL evidence checkout")
            && detail.contains("read as wildcards")
            && detail.contains("rename or move the folder"),
        "{detail}"
    );
    assert_eq!(std::fs::read_dir(&star).unwrap().count(), 0, "{output}");
    assert!(stub_runs(&fixture).is_empty(), "the script never ran");
    assert_still_held(&fixture, "a checkout no rule can name");
}

/// Like [`held`], but the candidate commits the stub without the executable
/// bit, as a `curl -o` download saved at 100644 would.
fn held_non_executable(stub: Stub, command: &str) -> (Fixture, ReviewEvidenceHold) {
    let mut fixture = Fixture::new_with_required_commands(&[command]);
    install_substitute_worker(&mut fixture);
    let script = fixture.repo.join("scripts/codeql-rust-local.sh");
    std::fs::create_dir_all(script.parent().unwrap()).unwrap();
    std::fs::write(&script, stub_script(stub)).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o644)).unwrap();
    git(&fixture, &["add", "scripts"]);
    git(
        &fixture,
        &[
            "commit",
            "-q",
            "-m",
            "stub codeql without the executable bit",
        ],
    );
    fixture.admit();
    fixture.put_report(&json!({
        "schema_version": 1, "attempt_id": fixture.input["admission"]["attempt_id"],
        "verdict": "incomplete", "summary": "Reviewed on macOS; the Linux CodeQL run is owed.",
        "findings": [],
        "validation": [
            {"id": "V1", "command": "fixture check", "outcome": "passed", "role": "required"},
            {"id": "V2", "command": command, "outcome": "not_run", "role": "required"},
        ],
        "external_evidence": [{
            "kind": "codeql", "name": "Rust CodeQL (Linux)", "command": command, "artifact": EVIDENCE,
        }],
        "escalation": "A Linux CodeQL run is owed",
    }));
    run_review_pipeline(&fixture);
    let hold: ReviewEvidenceHold = serde_json::from_slice(
        &task::get_task_artifact(
            fixture.runtime.stored(),
            &fixture.task_id,
            REVIEW_EVIDENCE_HOLD_ARTIFACT,
        )
        .unwrap()
        .expect("the review settled into an evidence hold")
        .content,
    )
    .unwrap();
    std::fs::write(fixture.repo.join("candidate.txt"), "later\n").unwrap();
    git(&fixture, &["commit", "-q", "-am", "moved on"]);
    assert_ne!(git(&fixture, &["rev-parse", "HEAD"]), hold.candidate.commit);
    (fixture, hold)
}

fn assert_codeql_refusal_contract(detail: &str, refused_command: &str) {
    assert!(
        detail.starts_with(&format!(
            "`{refused_command}` is not an admitted CodeQL command:"
        )),
        "the refusal preserves the custom command: {detail}"
    );
    assert!(
        detail.contains(PUBLISHED_CODEQL_SCRIPT),
        "the refusal names the published script, not only a source-tree path: {detail}"
    );
    assert!(
        detail.contains("`scripts/codeql-rust-local.sh`"),
        "the refusal names the admitted program: {detail}"
    );
    assert!(
        detail.contains("`--ram <mib>`") && detail.contains("`--toolchain <version>`"),
        "the refusal names the admitted options: {detail}"
    );
    assert!(
        detail.contains("exactly one query selector"),
        "the refusal names the selector contract: {detail}"
    );
    assert!(
        detail.contains("chmod +x"),
        "the refusal states the executable-bit step a download needs: {detail}"
    );
    assert!(
        detail.contains("executable"),
        "the refusal names the executable bit the direct exec requires: {detail}"
    );
    assert!(
        detail.contains("100755"),
        "the refusal names the git mode the executable copy is committed as: {detail}"
    );
    assert!(
        detail.contains("A custom command is not fulfilled"),
        "the refusal says a custom command is not fulfilled: {detail}"
    );
}

/// The Linux fulfiller leaves declared macOS CodeQL holds pending at both tick
/// scheduling and direct step admission, while explicit Linux and legacy
/// unspecified-OS CodeQL holds still schedule and fulfil normally.
fn linux_fulfiller_leaves_macos_codeql_pending_and_fulfils_linux_and_unspecified() {
    // 1. Declared macOS CodeQL hold: direct admission refuses as
    //    `hold_not_current` before any host/Bubblewrap gate without running
    //    CodeQL or attaching a refusal log.
    let (mac_fixture, mut mac_hold) = held(Stub::Clean, CODEQL);
    configure_job(&mac_fixture, 1, None);
    mac_hold.requirements[0].os = Some(EvidenceHostOs::Macos);
    seed_persisted_hold(&mac_fixture, &mac_hold);

    let direct_key = format!("{}:{}", mac_hold.attempt_id, mac_hold.candidate.commit);
    let direct = orbit_engine::Dispatch::run_deterministic(
        &orbit_core::test_support::EngineHost::new(&mac_fixture.runtime),
        "fulfil_review_evidence",
        &json!({}),
        &json!({
            "task_id": mac_fixture.task_id,
            "hold_key": direct_key,
            "min_free_mib": 1,
        }),
        orbit_tools::ToolContext {
            reservation_owner: Some(orbit_tools::ReservationOwnerContext {
                owner_run_id: "jrun-direct-macos-codeql".into(),
                owner_metadata: None,
            }),
            ..orbit_tools::ToolContext::default()
        },
    )
    .unwrap();
    assert_eq!(direct["fulfilled"], false, "{direct}");
    assert_eq!(direct["reason"], "hold_not_current", "{direct}");
    assert_eq!(direct["retryable"], false, "{direct}");
    assert!(
        artifact(&mac_fixture, EVIDENCE_LOG).is_none(),
        "direct admission must not run CodeQL or attach a refusal log for macOS CodeQL"
    );
    assert_still_held(
        &mac_fixture,
        "macOS CodeQL left pending by direct admission",
    );

    let probe = orbit_exec::probe_bwrap();
    if !probe.available {
        orbit_exec::report_bwrap_deferral(
            "linux_fulfiller_leaves_macos_codeql_pending_and_fulfils_linux_and_unspecified",
            &probe.detail,
        );
        return;
    }

    let tick = orbit_core::app::review::run_review_evidence_fulfilment_tick(
        &mac_fixture.runtime,
        Utc::now(),
    )
    .unwrap();
    assert!(
        tick.dispatched.is_empty(),
        "Linux tick must not schedule a macOS CodeQL hold: {tick:?}"
    );
    assert_still_held(&mac_fixture, "macOS CodeQL left pending by tick");

    // 2. Explicit Linux (`Some(Linux)`) and legacy unspecified (`None`) CodeQL
    //    holds both schedule and fulfil on Linux.
    for declared_os in [Some(EvidenceHostOs::Linux), None] {
        let (fixture, mut hold) = held(Stub::Clean, CODEQL);
        configure_job(&fixture, 1, None);
        hold.requirements[0].os = declared_os;
        seed_persisted_hold(&fixture, &hold);

        let (_, output) = fulfil_once(&fixture);
        assert_eq!(
            output["fulfilled"], true,
            "os={declared_os:?} should fulfil on Linux: {output}"
        );
        assert_eq!(output["requeued"], true, "{output}");
        let evidence: ReviewExternalEvidence =
            serde_json::from_value(artifact(&fixture, EVIDENCE).expect("result attached on Linux"))
                .unwrap();
        assert_eq!(evidence.os, Some(EvidenceHostOs::Linux));
        assert!(evidence.matches_requirement(&hold.requirements[0], &hold.candidate));
    }
}

// Related boundary scenarios share the isolated table fixture.
crate::scenario_table!(
    a_held_codeql_check_runs_at_the_held_commit_and_its_result_requeues_review_scenarios,
    a_held_codeql_check_runs_at_the_held_commit_and_its_result_requeues_review,
    linux_fulfiller_leaves_macos_codeql_pending_and_fulfils_linux_and_unspecified,
    an_incomplete_failed_or_unadmitted_run_leaves_the_hold_with_a_typed_reason,
    a_codeql_finding_is_attached_and_routes_the_kept_candidate_to_repair,
    owner_fulfilment_refuses_reserved_aliases_in_a_persisted_hold_without_overwriting_review,
    owner_fulfilment_refuses_colliding_persisted_paths_before_running,
    fulfilment_waits_for_disk_and_retries_a_disk_refusal_a_bounded_number_of_times,
    a_held_host_sandbox_test_runs_at_the_held_commit_and_its_result_requeues_review,
    a_fixture_owned_host_invocation_signal_survives_checkout_cleanup,
    a_host_sandbox_test_that_skips_or_fails_leaves_the_hold_with_a_typed_reason
);
