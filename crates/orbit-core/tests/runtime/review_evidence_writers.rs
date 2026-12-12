//! [ORB-14530] External review evidence counts only from a trusted writer. A
//! result an agent attached, even one planted for its own tree before review,
//! never reaches the reviewer as satisfied, never settles a review, and never
//! releases an evidence hold; an operator's result and log still do.

use orbit_core::app::task;
use orbit_types::task::TaskStatus;
use orbit_types::workflow::{
    EvidenceHostOs, JobRunState, REVIEW_EVIDENCE_HOLD_ARTIFACT, REVIEW_GATE_ARTIFACT,
    ReviewCertificate, ReviewEvidenceHold, ReviewEvidenceKind, ValidationOutcome,
};
use serde_json::{Value, json};

use super::review_continuation::{
    attach, attach_as_operator, interrupted_report, manifest, run_review_pipeline,
};
use super::review_gate_audit::Fixture;

const COMMAND: &str = "scripts/codeql-rust-local.sh";

const RESULT: &str = "evidence/codeql-rust-linux.json";

const LOG: &str = "evidence/codeql-rust-linux.log.json";

/// An `orbit.task.artifact` call input for its `put` action.
fn family_put(mut input: Value) -> Value {
    input["action"] = json!("put");
    input
}

fn git(fixture: &Fixture, args: &[&str]) -> String {
    let mut command = crate::git_test_support::command();
    let output = command
        .args(args)
        .current_dir(&fixture.repo)
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap().trim().to_string()
}

fn artifact<T: serde::de::DeserializeOwned>(fixture: &Fixture, path: &str) -> T {
    serde_json::from_slice(
        &task::get_task_artifact(fixture.runtime.stored(), &fixture.task_id, path)
            .unwrap()
            .unwrap()
            .content,
    )
    .unwrap()
}

fn status(fixture: &Fixture) -> TaskStatus {
    task::get_task(fixture.runtime.stored(), &fixture.task_id)
        .unwrap()
        .status
}

fn last_event(fixture: &Fixture) -> String {
    task::get_task_history(fixture.runtime.stored(), &fixture.task_id)
        .unwrap()
        .last()
        .unwrap()
        .event
        .clone()
}

fn refused_agent_hold_does_not_fail_later_artifact_writes_or_review_admission() {
    let mut fixture = Fixture::new();
    let source = fixture
        .repo
        .join(".orbit/tmp")
        .join(REVIEW_EVIDENCE_HOLD_ARTIFACT);
    std::fs::create_dir_all(source.parent().unwrap()).unwrap();
    std::fs::write(&source, "{").unwrap();

    orbit_core::adapter::tool_execution::run_tool(
        fixture.runtime.run(),
        "orbit.task.artifact.put",
        json!({
            "id": fixture.task_id,
            "model": "codex",
            "path": REVIEW_EVIDENCE_HOLD_ARTIFACT,
            "source_path": source,
        }),
    )
    .expect_err("an agent cannot write the system's evidence hold");
    assert!(
        task::get_task_artifact(
            fixture.runtime.stored(),
            &fixture.task_id,
            REVIEW_EVIDENCE_HOLD_ARTIFACT
        )
        .unwrap()
        .is_none()
    );

    let later_artifact = fixture.repo.join(".orbit/tmp/later-evidence.json");
    std::fs::write(&later_artifact, "{\"result\":\"ready\"}").unwrap();
    orbit_core::adapter::tool_execution::run_tool(
        fixture.runtime.run(),
        "orbit.task.artifact.put",
        json!({
            "id": fixture.task_id,
            "model": "codex",
            "path": "evidence/later.json",
            "source_path": later_artifact,
        }),
    )
    .expect("a refused hold must not make a later artifact write fail");
    assert_eq!(
        task::get_task_artifact(
            fixture.runtime.stored(),
            &fixture.task_id,
            "evidence/later.json"
        )
        .unwrap()
        .unwrap()
        .content,
        b"{\"result\":\"ready\"}"
    );

    fixture.admit();
    assert_eq!(fixture.input["admission"]["applies"], true);
    assert_eq!(fixture.input["admission"]["decision"], "admitted");
}

fn agent_written_evidence_neither_reaches_the_reviewer_nor_settles_nor_releases_a_hold() {
    let mut fixture = Fixture::new_with_required_commands(&[COMMAND]);
    let tree = git(&fixture, &["rev-parse", "HEAD^{tree}"]);
    let planted = json!({
        "schema_version": 1, "attempt_id": "planted",
        "candidate": {"commit": git(&fixture, &["rev-parse", "HEAD"]), "tree": tree},
        "kind": "codeql", "name": "Linux CodeQL (rust)", "command": COMMAND,
        "outcome": "passed", "log_artifact": LOG,
    });
    // The implementer plants a passing result for its own tree before any
    // review, with no hold present.
    attach(&fixture, LOG, &json!({"output": "never ran"}));
    attach(&fixture, RESULT, &planted);

    fixture.admit();
    let input = manifest(&fixture);
    assert_eq!(
        input.candidate.tree, tree,
        "the planted result names the reviewed tree"
    );
    assert!(
        input.satisfied_external_evidence.is_empty(),
        "an agent-written result must not reach the reviewer as satisfied"
    );

    // A reviewer that cannot run the check names it. Settlement must not
    // reconcile the planted result into a passing verdict.
    let mut report = interrupted_report(&fixture);
    report["external_evidence"] = json!([{
        "kind": "codeql", "name": "Linux CodeQL (rust)", "command": COMMAND, "artifact": RESULT,
    }]);
    report["validation"].as_array_mut().unwrap().push(json!({
        "id": "V2", "command": COMMAND, "outcome": "not_run", "role": "required",
    }));
    fixture.put_report(&report);
    run_review_pipeline(&fixture);
    let certificate: ReviewCertificate = artifact(&fixture, REVIEW_GATE_ARTIFACT);
    assert!(
        !certificate.verdict.passed(),
        "an agent-written result must not settle the review: {:?}",
        certificate.verdict
    );
    let hold: ReviewEvidenceHold = artifact(&fixture, REVIEW_EVIDENCE_HOLD_ARTIFACT);
    assert_eq!(
        orbit_core::app::run::show_job_run(fixture.runtime.run(), &hold.run_id)
            .unwrap()
            .state,
        JobRunState::Held
    );
    assert_eq!(last_event(&fixture), "review_awaiting_evidence");

    // Re-putting the result under the hold does not release it.
    let mut result = planted.clone();
    result["attempt_id"] = json!(hold.attempt_id);
    result["candidate"] = serde_json::to_value(&hold.candidate).unwrap();
    attach(&fixture, RESULT, &result);
    assert_eq!(status(&fixture), TaskStatus::InProgress);
    assert_eq!(last_event(&fixture), "review_awaiting_evidence");

    // An operator's result beside the agent's log is still not a pair.
    attach_as_operator(&fixture, RESULT, &result);
    assert_eq!(
        status(&fixture),
        TaskStatus::InProgress,
        "a result whose log an agent wrote must not release the hold"
    );
    attach_as_operator(&fixture, LOG, &json!({"output": "operator ran it"}));
    assert_eq!(status(&fixture), TaskStatus::Backlog);
    assert_eq!(last_event(&fixture), "review_evidence_received");
}

fn mcp_agent_artifact_put_never_inherits_the_hosts_human_operator_identity() {
    use orbit_types::tool::{McpCapability, McpTransport, ToolSessionContext};
    use std::collections::BTreeSet;

    let fixture = Fixture::new();
    let runtime = orbit_core::runtime::with_actor(
        fixture.runtime.clone(),
        orbit_core::runtime::context::ActorIdentity::human("human:operator"),
    );
    let source = fixture.repo.join(".orbit/tmp/operator-looking.json");
    std::fs::create_dir_all(source.parent().unwrap()).unwrap();
    std::fs::write(&source, b"{\"output\":\"agent supplied\"}").unwrap();
    // Even a server with operator grants is a transport-backed caller, not
    // the native human entry. Client labels and omitted models grant nothing.
    for capability in [McpCapability::Agent, McpCapability::Operator] {
        for model in [None, Some("codex")] {
            let path = format!("evidence/{capability:?}-{model:?}.json");
            let input =
                json!({"id": fixture.task_id, "source_path": source, "path": path, "model": model});
            let session = ToolSessionContext {
                transport: Some(McpTransport::Local),
                effective_capabilities: BTreeSet::from([capability]),
                self_reported_actor: Some("human:operator".into()),
                ..Default::default()
            };
            let mut forged = input.clone();
            forged["operator_decision_authority"] = json!(true);
            forged["writer"] = json!("operator");
            forged["created_by"] = json!("human:operator");
            let before =
                task::get_task_artifact_manifest(runtime.stored(), &fixture.task_id).unwrap();
            orbit_core::adapter::command::execute_tool_command_with_session_context(
                runtime.run(),
                "orbit.task.artifact",
                family_put(forged),
                None,
                None,
                session.clone(),
            )
            .expect_err("input fields cannot manufacture writer authority");
            assert_eq!(
                task::get_task_artifact_manifest(runtime.stored(), &fixture.task_id).unwrap(),
                before
            );
            orbit_core::adapter::command::execute_tool_command_with_session_context(
                runtime.run(),
                "orbit.task.artifact",
                family_put(input),
                None,
                None,
                session,
            )
            .unwrap();
            let stored =
                task::get_task_artifact_manifest(runtime.stored(), &fixture.task_id).unwrap();
            assert_eq!(
                stored.iter().find(|file| file.path == path).unwrap().writer,
                None,
                "MCP must not borrow its host's human identity"
            );
        }
    }
    for actor in [
        orbit_core::runtime::context::ActorIdentity::unknown(),
        orbit_core::runtime::context::ActorIdentity::agent("human:operator"),
    ] {
        orbit_core::adapter::command::execute_tool_command_with_session_context(
            (orbit_core::runtime::with_actor(runtime.clone(), actor)).run(),
            "orbit.task.artifact",
            json!({"action": "put", "id": fixture.task_id, "source_path": source, "path": "evidence/override.json"}),
            None, None,
            ToolSessionContext {
                effective_capabilities: BTreeSet::from([McpCapability::Operator]),
                ..Default::default()
            },
        ).unwrap();
        assert_eq!(
            task::get_task_artifact_manifest(runtime.stored(), &fixture.task_id)
                .unwrap()
                .iter()
                .find(|file| file.path == "evidence/override.json")
                .unwrap()
                .writer,
            None,
            "operator capability alone cannot turn an unknown or agent actor into a human writer"
        );
    }
}

/// [ORB-24656] An accepted review with no findings whose required check
/// passed only because a Bubblewrap-confined test self-deferred: settlement
/// reads the `DEFERRED: bubblewrap unavailable:` notice in the record
/// itself, holds for the Linux `host_sandbox_test` run of that test, and
/// does not block as `validation_incomplete`, even though the reviewer
/// named no `external_evidence` and no narrow record for it.
fn an_accepted_bubblewrap_deferral_the_reviewer_did_not_name_holds_for_host_evidence() {
    let mut fixture = Fixture::new();
    fixture.admit();
    let command = "cargo test -p orbit-cli --test tool \
                   claimed_review_artifacts_cross_the_broker_from_a_confined_reviewer";
    fixture.put_report(&json!({
        "schema_version": 1,
        "attempt_id": fixture.input["admission"]["attempt_id"],
        "verdict": "accept", "summary": "Checked the change; no findings.",
        "findings": [],
        "validation": [
            {"id": "V1", "command": "fixture check", "outcome": "passed", "role": "required"},
            {"id": "V2", "command": command, "outcome": "passed", "role": "required",
             "deferred": ["DEFERRED: bubblewrap unavailable: \
                 claimed_review_artifacts_cross_the_broker_from_a_confined_reviewer: \
                 bwrap: No permissions to create a new namespace"]},
        ],
    }));
    let refused = fixture
        .settle()
        .expect_err("a deferred sandbox test holds for host evidence, not a pass")
        .to_string();
    assert!(
        refused.contains("review_awaiting_evidence"),
        "held, not blocked: {refused}"
    );
    assert!(!refused.contains("review_gate_blocked"), "{refused}");
    let certificate: ReviewCertificate = artifact(&fixture, REVIEW_GATE_ARTIFACT);
    assert!(!certificate.verdict.passed(), "{:?}", certificate.verdict);
    let escalation = certificate.escalation.as_deref().unwrap_or_default();
    assert!(
        escalation.contains("owed_evidence")
            && escalation
                .contains("claimed_review_artifacts_cross_the_broker_from_a_confined_reviewer"),
        "the hold names the deferred test, not validation_incomplete: {escalation}"
    );
    assert!(
        !escalation.contains("validation_incomplete"),
        "{escalation}"
    );
    let hold: ReviewEvidenceHold = artifact(&fixture, REVIEW_EVIDENCE_HOLD_ARTIFACT);
    assert_eq!(hold.requirements.len(), 1, "{hold:?}");
    let requirement = &hold.requirements[0];
    assert_eq!(requirement.kind, ReviewEvidenceKind::HostSandboxTest);
    assert_eq!(requirement.os, Some(EvidenceHostOs::Linux));
    assert_eq!(requirement.command, command);
    assert_eq!(
        certificate.owed_evidence, hold.requirements,
        "the certificate records the synthesized owed evidence"
    );
    let broad = certificate
        .validation
        .iter()
        .find(|record| record.id.as_deref() == Some("V2"))
        .expect("the record stays on the certificate");
    assert_eq!(
        broad.outcome,
        ValidationOutcome::NotRun,
        "the deferred pass is reset to the owed record: {broad:?}"
    );
    assert!(broad.deferred.is_empty(), "{broad:?}");
    assert_eq!(status(&fixture), TaskStatus::InProgress);
    assert_eq!(last_event(&fixture), "review_awaiting_evidence");
}

/// [ORB-24656] A reviewer-named Linux run of the same test name in another
/// package covers no deferral: settlement owes the deferred test in the
/// record's own `cargo test` scope, so a passing run of a different test
/// never releases the hold.
fn a_named_run_of_the_same_test_in_another_package_does_not_cover_a_bubblewrap_deferral() {
    let mut fixture = Fixture::new();
    fixture.admit();
    let test = "claimed_review_artifacts_cross_the_broker_from_a_confined_reviewer";
    let command = format!("cargo test -p orbit-cli --test tool {test}");
    let elsewhere = format!("cargo test -p orbit-core --test runtime {test}");
    fixture.put_report(&json!({
        "schema_version": 1,
        "attempt_id": fixture.input["admission"]["attempt_id"],
        "verdict": "accept", "summary": "Checked the change; no findings.",
        "findings": [],
        "external_evidence": [{
            "kind": "host_sandbox_test", "name": "orbit-core runtime", "command": elsewhere,
            "artifact": "evidence/host-sandbox/elsewhere.json", "os": "linux",
        }],
        "validation": [
            {"id": "V1", "command": "fixture check", "outcome": "passed", "role": "required"},
            {"id": "V2", "command": command, "outcome": "passed", "role": "required",
             "deferred": [format!(
                 "DEFERRED: bubblewrap unavailable: {test}: \
                 bwrap: No permissions to create a new namespace"
             )]},
            {"id": "V3", "command": elsewhere, "outcome": "not_run", "role": "required"},
        ],
    }));
    let refused = fixture
        .settle()
        .expect_err("a deferred sandbox test holds for host evidence, not a pass")
        .to_string();
    assert!(
        refused.contains("review_awaiting_evidence"),
        "held, not blocked: {refused}"
    );
    let hold: ReviewEvidenceHold = artifact(&fixture, REVIEW_EVIDENCE_HOLD_ARTIFACT);
    assert!(
        hold.requirements
            .iter()
            .any(|required| required.command == command),
        "the deferred test is owed in its own scope, not the other package's run: {:?}",
        hold.requirements
    );
    let certificate: ReviewCertificate = artifact(&fixture, REVIEW_GATE_ARTIFACT);
    let broad = certificate
        .validation
        .iter()
        .find(|record| record.id.as_deref() == Some("V2"))
        .expect("the record stays on the certificate");
    assert_eq!(broad.outcome, ValidationOutcome::NotRun, "{broad:?}");
    assert!(broad.deferred.is_empty(), "{broad:?}");
    assert_eq!(status(&fixture), TaskStatus::InProgress);
}

/// [ORB-24665] When Bubblewrap evidence synthesis encounters an independent named
/// requirement whose canonical locator or derived log would collide with the
/// default synthesized locator (e.g. `evidence/host-sandbox/bubblewrap-probe.log.json`),
/// it allocates a noncolliding derived locator (`...-2.json`) and reaches an
/// evidence hold instead of blocking.
fn synthesized_bubblewrap_requirements_avoid_derived_log_collisions() {
    let mut fixture = Fixture::new();
    fixture.admit();
    let test = "probe";
    let command = format!("cargo test -p orbit-cli --test tool {test}");
    let independent_command = "cargo test -p orbit-cli --test tool independent_probe";
    let colliding_log_artifact = "evidence/host-sandbox/bubblewrap-probe.log.json";

    fixture.put_report(&json!({
        "schema_version": 1,
        "attempt_id": fixture.input["admission"]["attempt_id"],
        "verdict": "accept", "summary": "Checked the change; no findings.",
        "findings": [],
        "external_evidence": [{
            "kind": "host_sandbox_test", "name": "independent probe", "command": independent_command,
            "artifact": colliding_log_artifact, "os": "linux",
        }],
        "validation": [
            {"id": "V1", "command": "fixture check", "outcome": "passed", "role": "required"},
            {"id": "V2", "command": "cargo test -p orbit-cli --test tool module", "outcome": "passed", "role": "required",
             "deferred": [format!(
                 "DEFERRED: bubblewrap unavailable: {test}: \
                 bwrap: No permissions to create a new namespace"
             )]},
            {"id": "V3", "command": independent_command, "outcome": "not_run", "role": "required"},
        ],
    }));
    let refused = fixture
        .settle()
        .expect_err("a deferred sandbox test holds for host evidence, not a pass")
        .to_string();
    assert!(
        refused.contains("review_awaiting_evidence"),
        "held, not blocked: {refused}"
    );
    assert!(!refused.contains("review_gate_blocked"), "{refused}");
    let hold: ReviewEvidenceHold = artifact(&fixture, REVIEW_EVIDENCE_HOLD_ARTIFACT);
    assert_eq!(hold.requirements.len(), 2, "{hold:?}");
    let synthesized = hold
        .requirements
        .iter()
        .find(|req| req.command == command)
        .expect("the synthesized requirement is in the hold");
    assert_eq!(
        synthesized.artifact, "evidence/host-sandbox/bubblewrap-probe-2.json",
        "synthesized requirement avoided the colliding derived log: {synthesized:?}"
    );
    let independent = hold
        .requirements
        .iter()
        .find(|req| req.command == independent_command)
        .expect("independent requirement is in the hold");
    assert_eq!(independent.artifact, colliding_log_artifact);

    // Noncolliding control: an independent requirement with a disjoint locator
    // leaves the default synthesized locator intact.
    let mut control_fixture = Fixture::new();
    control_fixture.admit();
    let control_artifact = "evidence/host-sandbox/independent.json";
    control_fixture.put_report(&json!({
        "schema_version": 1,
        "attempt_id": control_fixture.input["admission"]["attempt_id"],
        "verdict": "accept", "summary": "Checked the change; no findings.",
        "findings": [],
        "external_evidence": [{
            "kind": "host_sandbox_test", "name": "independent probe", "command": independent_command,
            "artifact": control_artifact, "os": "linux",
        }],
        "validation": [
            {"id": "V1", "command": "fixture check", "outcome": "passed", "role": "required"},
            {"id": "V2", "command": "cargo test -p orbit-cli --test tool module", "outcome": "passed", "role": "required",
             "deferred": [format!(
                 "DEFERRED: bubblewrap unavailable: {test}: \
                 bwrap: No permissions to create a new namespace"
             )]},
            {"id": "V3", "command": independent_command, "outcome": "not_run", "role": "required"},
        ],
    }));
    let control_refused = control_fixture
        .settle()
        .expect_err("holds for evidence")
        .to_string();
    assert!(
        control_refused.contains("review_awaiting_evidence"),
        "control held: {control_refused}"
    );
    let control_hold: ReviewEvidenceHold =
        artifact(&control_fixture, REVIEW_EVIDENCE_HOLD_ARTIFACT);
    assert_eq!(control_hold.requirements.len(), 2, "{control_hold:?}");
    let control_synthesized = control_hold
        .requirements
        .iter()
        .find(|req| req.command == command)
        .expect("control synthesized requirement in hold");
    assert_eq!(
        control_synthesized.artifact, "evidence/host-sandbox/bubblewrap-probe.json",
        "control synthesized requirement uses default locator: {control_synthesized:?}"
    );

    // Canonical alias collision avoidance: an independent requirement with leading/trailing
    // spaces or alias formatting still reserves its canonical keys and triggers
    // noncolliding locator allocation.
    let mut alias_fixture = Fixture::new();
    alias_fixture.admit();
    let alias_log_artifact = " evidence/host-sandbox/bubblewrap-probe.log.json ";
    alias_fixture.put_report(&json!({
        "schema_version": 1,
        "attempt_id": alias_fixture.input["admission"]["attempt_id"],
        "verdict": "accept", "summary": "Checked the change; no findings.",
        "findings": [],
        "external_evidence": [{
            "kind": "host_sandbox_test", "name": "independent probe alias", "command": independent_command,
            "artifact": alias_log_artifact, "os": "linux",
        }],
        "validation": [
            {"id": "V1", "command": "fixture check", "outcome": "passed", "role": "required"},
            {"id": "V2", "command": "cargo test -p orbit-cli --test tool module", "outcome": "passed", "role": "required",
             "deferred": [format!(
                 "DEFERRED: bubblewrap unavailable: {test}: \
                 bwrap: No permissions to create a new namespace"
             )]},
            {"id": "V3", "command": independent_command, "outcome": "not_run", "role": "required"},
        ],
    }));
    let alias_refused = alias_fixture
        .settle()
        .expect_err("holds for evidence")
        .to_string();
    assert!(
        alias_refused.contains("review_awaiting_evidence"),
        "alias held: {alias_refused}"
    );
    let alias_hold: ReviewEvidenceHold = artifact(&alias_fixture, REVIEW_EVIDENCE_HOLD_ARTIFACT);
    assert_eq!(alias_hold.requirements.len(), 2, "{alias_hold:?}");
    let alias_synthesized = alias_hold
        .requirements
        .iter()
        .find(|req| req.command == command)
        .expect("alias synthesized requirement in hold");
    assert_eq!(
        alias_synthesized.artifact, "evidence/host-sandbox/bubblewrap-probe-2.json",
        "synthesized requirement avoided the colliding alias: {alias_synthesized:?}"
    );
}

const UNREACHED_TEST: &str = "cli_and_mcp_reach_host_backends_with_authoritative_identity";

/// Rewrite the fixture's one-commit candidate to change only `files`, then
/// settle an accepted review whose required `cargo test` run passed with a
/// Bubblewrap deferral of [`UNREACHED_TEST`]. With `named`, the reviewer also
/// names the narrow host run and records it `not_run`.
fn settle_deferred_bubblewrap_candidate(
    files: &[(&str, &str)],
    named: bool,
    named_run_failed: bool,
) -> (Fixture, Result<Value, orbit_engine::DispatchError>) {
    assert!(!named_run_failed || named, "a failed run must be named");
    let mut fixture = Fixture::new();
    git(&fixture, &["checkout", "HEAD^", "--", "candidate.txt"]);
    for (path, content) in files {
        let path = fixture.repo.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }
    git(&fixture, &["add", "-A"]);
    git(&fixture, &["commit", "--amend", "-m", "candidate"]);
    fixture.admit();
    let broad = "cargo test -p orbit-cli --test tool";
    let narrow = format!("{broad} {UNREACHED_TEST}");
    let mut validation = vec![
        json!({"id": "V1", "command": "fixture check", "outcome": "passed", "role": "required"}),
        json!({"id": "V2", "command": broad, "outcome": "passed", "role": "required",
        "deferred": [orbit_exec::bwrap_deferral_notice(
            UNREACHED_TEST,
            "bwrap: No permissions to create a new namespace",
        )]}),
    ];
    let mut external = Vec::new();
    if named {
        let outcome = if named_run_failed {
            "failed"
        } else {
            "not_run"
        };
        validation
            .push(json!({"id": "V3", "command": narrow, "outcome": outcome, "role": "required"}));
        external.push(json!({
            "kind": "host_sandbox_test", "name": UNREACHED_TEST, "command": narrow,
            "artifact": "evidence/host-sandbox/plugin-broker.json", "os": "linux",
        }));
    }
    fixture.put_report(&json!({
        "schema_version": 1,
        "attempt_id": fixture.input["admission"]["attempt_id"],
        "verdict": "accept", "summary": "Checked the change; no findings.",
        "findings": [],
        "external_evidence": external,
        "validation": validation,
    }));
    let settled = fixture.settle();
    (fixture, settled)
}

/// [ORB-25096] An accepted review whose only open evidence is a Bubblewrap
/// test that self-deferred because the agent lane cannot nest Bubblewrap, for a
/// candidate that changes only test sources neither naming that test nor
/// touching a sandbox, settles passed instead of holding for host evidence
/// the host can never produce. Whether or not the reviewer named the narrow
/// run, the test is not owed because the candidate does not reach it.
fn an_unreached_bubblewrap_deferral_is_not_owed_as_host_evidence() {
    for named in [false, true] {
        let (fixture, settled) = settle_deferred_bubblewrap_candidate(
            &[
                (
                    "crates/orbit-cli/tests/task/tool_lifecycle.rs",
                    "pub fn fixture() {}\n",
                ),
                (
                    "crates/orbit-cli/tests/task/decision_cli.rs",
                    "fn decision_cli() {}\n",
                ),
                ("docs/notes.md", "A note.\n"),
            ],
            named,
            false,
        );
        settled.unwrap_or_else(|error| {
            panic!("named={named}: an unreached deferral must not hold or block: {error}")
        });
        let certificate: ReviewCertificate = artifact(&fixture, REVIEW_GATE_ARTIFACT);
        assert!(
            certificate.verdict.passed(),
            "named={named}: {certificate:?}"
        );
        assert!(
            certificate.owed_evidence.is_empty(),
            "named={named}: {certificate:?}"
        );
        assert!(
            task::get_task_artifact(
                fixture.runtime.stored(),
                &fixture.task_id,
                REVIEW_EVIDENCE_HOLD_ARTIFACT
            )
            .unwrap()
            .is_none(),
            "named={named}: no evidence hold"
        );
        let broad = certificate
            .validation
            .iter()
            .find(|record| record.id.as_deref() == Some("V2"))
            .expect("the record stays on the certificate");
        assert_eq!(broad.outcome, ValidationOutcome::Passed, "{broad:?}");
        assert!(broad.deferred.is_empty(), "{broad:?}");
        assert!(
            broad
                .note
                .as_deref()
                .unwrap_or_default()
                .contains("not owed"),
            "the certificate says why the deferral is not owed: {broad:?}"
        );
    }
}

/// [ORB-25096] The same deferral is still owed, and the review holds for the
/// Linux run of the test, when the candidate can reach it: it changes
/// production code, shared test support, a test source that names the test
/// or mentions a sandbox, or a source under a sandbox path.
fn a_reached_bubblewrap_deferral_still_holds_for_host_evidence() {
    let named_test = format!("fn {UNREACHED_TEST}() {{}}\n");
    let cases: [(&str, &[(&str, &str)]); 5] = [
        (
            "production code",
            &[(
                "crates/orbit-exec/src/linux_sandbox/probe.rs",
                "pub fn probe() {}\n",
            )],
        ),
        (
            "the test's own source",
            &[(
                "crates/orbit-cli/tests/tool/plugin_broker.rs",
                named_test.as_str(),
            )],
        ),
        (
            "a test fixture that mentions bwrap only in its content",
            &[(
                "crates/orbit-cli/tests/tool/broker_fixture.rs",
                "// bwrap fixture\n",
            )],
        ),
        (
            "shared test support",
            &[(
                "crates/orbit-cli/tests/support/git_repo.rs",
                "pub fn repository_fixture() {}\n",
            )],
        ),
        (
            "a sandbox path",
            &[(
                "crates/orbit-cli/tests/tool/sandbox_support.rs",
                "pub fn helper() {}\n",
            )],
        ),
    ];
    for (case, files) in cases {
        for named in [false, true] {
            let (fixture, settled) = settle_deferred_bubblewrap_candidate(files, named, false);
            let refused = settled
                .expect_err("a reachable deferred sandbox test holds for host evidence")
                .to_string();
            assert!(
                refused.contains("review_awaiting_evidence"),
                "{case}, named={named}: held, not passed or blocked: {refused}"
            );
            let hold: ReviewEvidenceHold = artifact(&fixture, REVIEW_EVIDENCE_HOLD_ARTIFACT);
            assert!(
                hold.requirements.iter().any(|required| {
                    required.kind == ReviewEvidenceKind::HostSandboxTest
                        && required.command.ends_with(UNREACHED_TEST)
                }),
                "{case}, named={named}: the deferred test stays owed: {hold:?}"
            );
            assert_eq!(status(&fixture), TaskStatus::InProgress, "{case}");
        }
    }
}

/// [ORB-25096] Releasing a deferral for a changed sandbox test must not turn
/// a named failed run into an evidence hold or a passing review.
fn a_failed_named_bubblewrap_run_still_blocks() {
    let (fixture, settled) = settle_deferred_bubblewrap_candidate(
        &[(
            "crates/orbit-exec/src/linux_sandbox/probe.rs",
            "pub fn probe() {}\n",
        )],
        true,
        true,
    );
    let refused = settled.expect_err("a failed reached sandbox test cannot land");
    assert!(
        refused.to_string().contains("review_gate_blocked"),
        "a failed run blocks instead of becoming a hold: {refused}"
    );
    assert_eq!(status(&fixture), TaskStatus::InProgress);
    let certificate: ReviewCertificate = artifact(&fixture, REVIEW_GATE_ARTIFACT);
    assert!(!certificate.verdict.passed(), "{certificate:?}");
    assert!(
        task::get_task_artifact(
            fixture.runtime.stored(),
            &fixture.task_id,
            REVIEW_EVIDENCE_HOLD_ARTIFACT
        )
        .unwrap()
        .is_none(),
        "failed test evidence blocks, without an evidence hold"
    );
    let failed = certificate
        .validation
        .iter()
        .find(|record| record.id.as_deref() == Some("V3"))
        .expect("the named host run stays on the certificate");
    assert_eq!(failed.outcome, ValidationOutcome::Failed, "{failed:?}");
}

// Related boundary scenarios share the isolated table fixture.
crate::scenario_table!(
    refused_agent_hold_does_not_fail_later_artifact_writes_or_review_admission_scenarios,
    refused_agent_hold_does_not_fail_later_artifact_writes_or_review_admission,
    agent_written_evidence_neither_reaches_the_reviewer_nor_settles_nor_releases_a_hold,
    mcp_agent_artifact_put_never_inherits_the_hosts_human_operator_identity,
    an_accepted_bubblewrap_deferral_the_reviewer_did_not_name_holds_for_host_evidence,
    a_named_run_of_the_same_test_in_another_package_does_not_cover_a_bubblewrap_deferral,
    synthesized_bubblewrap_requirements_avoid_derived_log_collisions,
    an_unreached_bubblewrap_deferral_is_not_owed_as_host_evidence,
    a_reached_bubblewrap_deferral_still_holds_for_host_evidence,
    a_failed_named_bubblewrap_run_still_blocks
);
