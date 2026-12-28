//! [ORB-24143] An implementer whose successful response fails only the output
//! contract (a bare `task_artifacts` file name, or criteria lists of the wrong
//! shape) is asked once, in the same implement step, for a corrected envelope.
//! The engine repeats no side effect and runs no retry or recovery; a response
//! still malformed afterwards is refused with the ordinary message.
//!
//! The provider is a scripted `grok` that numbers its invocations, appends a
//! line to a side-effect file only when it is not asked for a correction (as
//! an agent filing tasks would), and prints the scripted envelope.

use orbit_common::OrbitError;
use orbit_engine::Dispatch;
use orbit_engine::test_support::impl_test_host;
use orbit_types::task::{Task, TaskHistoryEntry};
use orbit_types::workflow::activity_job::V2AuditEventKind;
use orbit_types::workflow::{OwedCriterion, UnmetCriteriaReport};
use serde_json::json;
use std::sync::Mutex;

use super::*;
use crate::git_fixture;

const MALFORMED_REFUSAL: &str =
    "must be an object with exactly string `path` and `source_path` fields";

/// The one criterion the fixture's task pilot typed post-deploy.
const POST_DEPLOY_CRITERION: usize = 1;

struct CorrectionHost {
    cli: ScriptHost,
    delivered: Mutex<u32>,
    /// One entry per persisted invocation trace, in order: `true` when the
    /// dispatch's input carries `contract_correction`.
    traces: Mutex<Vec<bool>>,
    /// The fixture task's history.
    history: Mutex<Vec<TaskHistoryEntry>>,
    /// Criteria numbers of every admitted owed claim.
    admitted: Mutex<Vec<usize>>,
}

impl_test_host! {
    impl Dispatch for CorrectionHost {
        fn resolve_cli_executor(
            &self,
            provider: &str,
        ) -> Result<ResolvedCliExecutor, DispatchError> {
            Dispatch::resolve_cli_executor(&self.cli, provider)
        }

        fn run_deterministic(
            &self,
            action: &str,
            _: &Value,
            _: &Value,
            _: orbit_tools::ToolContext,
        ) -> Result<Value, DispatchError> {
            match action {
                "delivery_sentinel" => {
                    *self.delivered.lock().unwrap() += 1;
                    Ok(json!({}))
                }
                "contract_recovery" => Ok(json!({})),
                _ => Err(DispatchError::DeterministicActionFailed {
                    action: action.to_string(),
                    message: "unexpected deterministic action".to_string(),
                }),
            }
        }
    }
}

impl_test_host! {
    impl HostEnvironment for CorrectionHost {
        fn admit_owed_criteria(
            &self,
            _task_id: &str,
            _run_id: &str,
            owed: &[OwedCriterion],
        ) -> Result<(), OrbitError> {
            if let Some(entry) = owed
                .iter()
                .find(|entry| entry.criterion != POST_DEPLOY_CRITERION)
            {
                return Err(OrbitError::InvalidInput(format!(
                    "criterion {} is not typed post_deploy",
                    entry.criterion
                )));
            }
            self.admitted
                .lock()
                .unwrap()
                .extend(owed.iter().map(|entry| entry.criterion));
            Ok(())
        }
    }
}

impl_test_host! { impl RuntimeHostRunSettings for CorrectionHost {} }

impl_test_host! {
    impl RunLifecycle for CorrectionHost {
        fn get_task(&self, id: &str) -> Result<Task, OrbitError> {
            Ok(serde_json::from_value(json!({
                "id": id, "title": "Fixture", "description": "Fixture",
                "acceptance_criteria": ["one", "`merged::named_test` passes once merged."],
                "status": "in-progress", "priority": "medium", "task_type": "bug",
                "tags": [], "context_files": [],
                "created_at": chrono::Utc::now(), "updated_at": chrono::Utc::now(),
            }))
            .unwrap())
        }

        fn get_task_history(&self, _: &str) -> Result<Vec<TaskHistoryEntry>, OrbitError> {
            Ok(self.history.lock().unwrap().clone())
        }

        fn apply_task_automation_update(
            &self,
            _: &str,
            update: orbit_engine::TaskAutomationUpdate,
        ) -> Result<(), OrbitError> {
            self.history.lock().unwrap().extend(update.append_history);
            Ok(())
        }
    }
}

impl_test_host! {
    impl Recovery for CorrectionHost {
        fn persist_invocation_trace(
            &self,
            _job_run_id: &str,
            _activity_id: &str,
            input: &Value,
            _invocation: &orbit_engine::DispatchInvocationTrace,
        ) -> Result<(), DispatchError> {
            self.traces
                .lock()
                .unwrap()
                .push(input.get("contract_correction").is_some());
            Ok(())
        }
    }
}

impl_test_host! { impl ReviewGate for CorrectionHost {} }

struct Run {
    outcome: orbit_engine::activity_job::JobOutcome,
    events: Vec<orbit_types::workflow::activity_job::V2AuditEvent>,
    invocations: usize,
    side_effects: usize,
    correction_envelope: Option<Value>,
    delivered: u32,
    /// Persisted invocation traces in order, `true` for the correction's.
    traces: Vec<bool>,
    history: Vec<TaskHistoryEntry>,
    admitted: Vec<usize>,
}

/// A successful envelope whose `result` is `result`.
fn success_envelope(result: &Value) -> Value {
    json!({"schemaVersion":1,"status":"success","result":result,"error":null})
}

fn envelope_payload(envelope: &Value) -> String {
    json!({"text": envelope.to_string(), "stopReason": "stop"}).to_string()
}

/// Run `implement_one` then a delivery sentinel against a provider whose
/// successful results are `first` and `corrected`.
fn run_implementer(label: &str, first: &Value, corrected: &Value) -> Run {
    run_implementer_envelopes(
        label,
        &success_envelope(first),
        &success_envelope(corrected),
        0,
    )
}

/// Run `implement_one` then a delivery sentinel against a provider that
/// answers the full envelope `first` to the first invocation and `corrected`
/// to a correction, which exits with `corrected_exit`. A declared `failed`
/// envelope is protocol-valid only with a non-zero exit.
fn run_implementer_envelopes(
    label: &str,
    first: &Value,
    corrected: &Value,
    corrected_exit: u8,
) -> Run {
    run_implementer_envelopes_with_recovery(label, first, corrected, corrected_exit, false, None)
}

fn run_implementer_envelopes_with_recovery(
    label: &str,
    first: &Value,
    corrected: &Value,
    corrected_exit: u8,
    with_recovery: bool,
    recovered_first: Option<&Value>,
) -> Run {
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().join("state");
    fs::create_dir(&state).unwrap();
    let script = format!(
        "#!/bin/sh\n\
         state='{state}'\n\
         n=$(cat \"$state/count\" 2>/dev/null || echo 0)\n\
         n=$((n+1))\n\
         echo \"$n\" > \"$state/count\"\n\
         cat > \"$state/prompt-$n\"\n\
         if grep -q 'contract_correction\":' \"$state/prompt-$n\"; then\n\
         cat <<'PAYLOAD'\n{corrected}\nPAYLOAD\n\
         exit {corrected_exit}\n\
         else\n\
         echo filed >> \"$state/side-effects\"\n\
         if [ \"$n\" -ge 3 ]; then\n\
         cat <<'PAYLOAD'\n{recovered_first}\nPAYLOAD\n\
         else\n\
         cat <<'PAYLOAD'\n{first}\nPAYLOAD\n\
         fi\n\
         fi\n",
        state = state.display(),
        first = envelope_payload(first),
        recovered_first = envelope_payload(recovered_first.unwrap_or(first)),
        corrected = envelope_payload(corrected),
        corrected_exit = corrected_exit,
    );
    let fake = fake_cli("grok", &script).unwrap();
    let host = CorrectionHost {
        cli: ScriptHost::new(fake.cli_path()),
        delivered: Mutex::new(0),
        traces: Mutex::new(Vec::new()),
        history: Mutex::default(),
        admitted: Mutex::default(),
    };
    let run_id = format!("contract-correction-{label}");
    let (writer, _) = build_writer(&fixture.path().join("audit"), &run_id).unwrap();
    let mut spec = cli_agent_loop_spec(Some(Provider::Grok));
    spec.model = None;
    let mut job = load_job_asset(
        &json!({
            "schemaVersion":2,"kind":"Job","metadata":{"name":"contract_correction_fixture"},
            "spec":{"state":"enabled","kind":"workflow","steps":[
                {"id":"implement_one","spec":ActivityV2Spec::AgentLoop(spec)},
                {"id":"git_commit","spec":{"type":"deterministic","action":"delivery_sentinel","config":{}}},
            ]},
        })
        .to_string(),
    )
    .unwrap()
    .spec;
    if let JobV2StepBody::Target(target) = &mut job.steps[0].body {
        target.activity_name = Some("agent_implement".into());
    }
    if with_recovery {
        job.steps[0].recovery_activity = Some("contract_recovery".into());
        job.steps[0].resolved_recovery_activity = Some(ActivityV2 {
            description: String::new(),
            input_schema_json: Value::Null,
            output_schema_json: Value::Null,
            fs_profile: None,
            spec: ActivityV2Spec::Deterministic(DeterministicSpec {
                action: "contract_recovery".into(),
                config: Value::Null,
            }),
        });
    }
    let outcome = execute_job_with_resume(
        &job,
        json!({"task_id":"fixture-task","workspace_path":fixture.path(),"claimed":false}),
        &run_id,
        writer.clone(),
        &host,
        None,
    )
    .unwrap();
    let invocations = fs::read_to_string(state.join("count"))
        .map(|count| count.trim().parse().unwrap())
        .unwrap_or(0);
    let side_effects = fs::read_to_string(state.join("side-effects"))
        .map(|lines| lines.lines().count())
        .unwrap_or(0);
    let correction_envelope = fs::read_to_string(state.join("prompt-2"))
        .ok()
        .map(|prompt| {
            let envelope = prompt.split_once("Execution envelope:\n").unwrap().1;
            serde_json::from_str(envelope.trim()).unwrap()
        });
    let delivered = *host.delivered.lock().unwrap();
    let traces = host.traces.lock().unwrap().clone();
    let events = writer.events_snapshot().unwrap();
    let history = host.history.lock().unwrap().clone();
    let admitted = host.admitted.lock().unwrap().clone();
    Run {
        outcome,
        events,
        invocations,
        side_effects,
        correction_envelope,
        delivered,
        traces,
        history,
        admitted,
    }
}

fn corrections(run: &Run) -> Vec<(&str, &str)> {
    run.events
        .iter()
        .filter_map(|event| match &event.kind {
            V2AuditEventKind::StepContractCorrection {
                step_id,
                field,
                outcome,
                ..
            } if step_id == "implement_one" => Some((field.as_str(), outcome.as_str())),
            _ => None,
        })
        .collect()
}

fn no_retry_or_recovery(run: &Run) -> bool {
    !run.events.iter().any(|event| {
        matches!(
            event.kind,
            V2AuditEventKind::StepRetry { .. }
                | V2AuditEventKind::StepRecoveryAttempted { .. }
                | V2AuditEventKind::StepPostRecoveryAttempt { .. }
                | V2AuditEventKind::FinalRecoveryAttempted { .. }
        )
    })
}

#[test]
fn a_malformed_task_artifacts_entry_is_corrected_within_the_implement_step() {
    git_fixture::isolated(
        module_path!(),
        "a_malformed_task_artifacts_entry_is_corrected_within_the_implement_step",
        || {
            let first = json!({
                "execution_summary": "Filed three tasks.",
                "task_artifacts": ["code-org-scan.json"],
            });
            // The correction restates only the corrected field.
            let corrected = json!({
                "task_artifacts": [{
                    "path": "code-org-scan.json",
                    "source_path": ".orbit/tmp/code-org-scan.json",
                }],
            });
            let run = run_implementer("corrected", &first, &corrected);

            assert!(run.outcome.success, "{:?}", run.outcome);
            assert_eq!(run.invocations, 2, "one implementation, one correction");
            assert_eq!(
                run.side_effects, 1,
                "the correction path files nothing a second time"
            );
            assert_eq!(run.delivered, 1, "delivery runs once, after the correction");
            assert_eq!(
                run.traces,
                [false, true],
                "the original and the corrected invocation are each persisted once"
            );
            assert_eq!(corrections(&run), [("task_artifacts", "requested")]);
            assert!(no_retry_or_recovery(&run), "{:?}", run.events);
            let started = run
                .events
                .iter()
                .filter(|event| {
                    matches!(&event.kind, V2AuditEventKind::StepStarted { step_id }
                        if step_id == "implement_one")
                })
                .count();
            assert_eq!(started, 1, "no second implement_one run");

            let output = &run.outcome.pipeline["implement_one"];
            assert_eq!(output["task_artifacts"], corrected["task_artifacts"]);
            assert_eq!(
                output["execution_summary"], "Filed three tasks.",
                "fields the correction does not restate are kept"
            );

            let correction = &run.correction_envelope.unwrap()["input"]["contract_correction"];
            assert_eq!(correction["field"], "task_artifacts");
            assert_eq!(correction["refused_value"], json!(["code-org-scan.json"]));
            assert!(
                correction["refusal"]
                    .as_str()
                    .unwrap()
                    .contains(MALFORMED_REFUSAL),
                "{correction}"
            );
        },
    );
}

#[test]
fn a_response_still_malformed_after_the_correction_is_refused_once() {
    git_fixture::isolated(
        module_path!(),
        "a_response_still_malformed_after_the_correction_is_refused_once",
        || {
            let first = json!({ "task_artifacts": ["code-org-scan.json"] });
            let still = json!({ "task_artifacts": ["scan.json"] });
            let run = run_implementer("still-malformed", &first, &still);

            assert!(!run.outcome.success, "{:?}", run.outcome);
            let message = run.outcome.message.as_deref().unwrap();
            assert!(
                message.contains(orbit_types::workflow::CONTRACT_REFUSAL_MARKER)
                    && message.contains("`task_artifacts[0]`")
                    && message.contains(MALFORMED_REFUSAL),
                "the existing refusal stands: {message}"
            );
            assert_eq!(run.invocations, 2, "the correction is asked once");
            assert_eq!(run.side_effects, 1);
            assert_eq!(run.delivered, 0, "a refused response delivers nothing");
            assert_eq!(
                run.traces,
                [false, true],
                "both invocations are persisted once"
            );
            assert_eq!(corrections(&run), [("task_artifacts", "requested")]);
        },
    );
}

#[test]
fn a_failed_correction_keeps_the_refusal_and_its_invocation_trace() {
    git_fixture::isolated(
        module_path!(),
        "a_failed_correction_keeps_the_refusal_and_its_invocation_trace",
        || {
            let first = json!({ "task_artifacts": ["code-org-scan.json"] });
            // The correction completes and declares failure instead of
            // returning a corrected envelope.
            let failed = json!({
                "schemaVersion": 1,
                "status": "failed",
                "result": {},
                "error": {"code": "correction_failed", "message": "could not restate the envelope"},
            });
            let run = run_implementer_envelopes(
                "correction-failed",
                &success_envelope(&first),
                &failed,
                1,
            );

            assert!(!run.outcome.success, "{:?}", run.outcome);
            let message = run.outcome.message.as_deref().unwrap();
            assert!(
                message.contains(orbit_types::workflow::CONTRACT_REFUSAL_MARKER)
                    && message.contains("`task_artifacts[0]`")
                    && message.contains(MALFORMED_REFUSAL),
                "the original refusal stands: {message}"
            );
            assert_eq!(run.invocations, 2, "the correction is asked once");
            assert_eq!(run.side_effects, 1, "the failed correction files nothing");
            assert_eq!(run.delivered, 0, "a refused response delivers nothing");
            assert_eq!(
                run.traces,
                [false, true],
                "the original and the failed correction are each persisted once"
            );
            assert_eq!(corrections(&run), [("task_artifacts", "requested")]);
        },
    );
}

#[test]
fn failed_correction_invocations_are_persisted_once_across_step_recovery() {
    git_fixture::isolated(
        module_path!(),
        "failed_correction_invocations_are_persisted_once_across_step_recovery",
        || {
            let first = json!({ "task_artifacts": ["code-org-scan.json"] });
            let failed = json!({
                "schemaVersion": 1,
                "status": "failed",
                "result": {},
                "error": {"code": "correction_failed", "message": "could not restate the envelope"},
            });
            let run = run_implementer_envelopes_with_recovery(
                "correction-failed-recovery",
                &success_envelope(&first),
                &failed,
                1,
                true,
                Some(&success_envelope(&json!({
                    "task_artifacts": [{
                        "path": "code-org-scan.json",
                        "source_path": ".orbit/tmp/code-org-scan.json",
                    }],
                }))),
            );

            assert!(run.outcome.success, "{:?}", run.outcome);
            assert_eq!(
                run.invocations, 3,
                "the post-recovery implementer succeeds once"
            );
            assert_eq!(
                run.side_effects, 2,
                "the recovered attempt is a new implementation"
            );
            assert_eq!(
                run.delivered, 1,
                "delivery follows the recovered implementation"
            );
            assert_eq!(
                run.traces,
                [false, true, false],
                "the failed correction and post-recovery implementation are persisted once"
            );
            assert_eq!(
                run.events
                    .iter()
                    .filter(|event| matches!(
                        event.kind,
                        V2AuditEventKind::StepRecoveryAttempted { .. }
                    ))
                    .count(),
                1,
                "the failed correction enters recovery once"
            );
            assert_eq!(
                run.events
                    .iter()
                    .filter(|event| matches!(
                        event.kind,
                        V2AuditEventKind::StepPostRecoveryAttempt { .. }
                    ))
                    .count(),
                1,
                "the implementer is rerun once after recovery"
            );
        },
    );
}

#[test]
fn a_well_formed_response_is_never_corrected() {
    git_fixture::isolated(
        module_path!(),
        "a_well_formed_response_is_never_corrected",
        || {
            let first = json!({ "task_artifacts": [{
                "path": "scan.json", "source_path": ".orbit/tmp/scan.json",
            }] });
            let run = run_implementer("well-formed", &first, &first);

            assert!(run.outcome.success, "{:?}", run.outcome);
            assert_eq!(run.invocations, 1);
            assert!(corrections(&run).is_empty());
        },
    );
}

fn unmet(criterion: usize) -> Value {
    json!({"criterion": criterion, "status": "partial", "reason": "one host was unreadable"})
}

fn owed(criterion: usize) -> Value {
    json!({"criterion": criterion, "host": "host-a", "command": "measure", "target": "p95 <= 1 ms"})
}

/// The criteria numbers of the unmet report recorded on the task.
fn reported_unmet(run: &Run) -> Vec<usize> {
    UnmetCriteriaReport::current(&run.history)
        .unwrap()
        .map(|report| {
            report
                .criteria
                .iter()
                .map(|entry| entry.criterion)
                .collect()
        })
        .unwrap_or_default()
}

/// One correction of `field` was asked, quoting `shape`, and the step then
/// delivered without retry or recovery.
fn assert_corrected(run: &Run, field: &str, refused: &Value, shape: &str) {
    assert!(run.outcome.success, "{:?}", run.outcome);
    assert_eq!(run.invocations, 2, "one implementation, one correction");
    assert_eq!(run.side_effects, 1, "the work is not run again");
    assert_eq!(run.delivered, 1);
    assert_eq!(run.traces, [false, true]);
    assert_eq!(corrections(run), [(field, "requested")]);
    assert!(no_retry_or_recovery(run), "{:?}", run.events);
    let envelope = run.correction_envelope.as_ref().unwrap();
    let correction = &envelope["input"]["contract_correction"];
    assert_eq!(correction["field"], field);
    assert_eq!(&correction["refused_value"], refused);
    let refusal = correction["refusal"].as_str().unwrap();
    assert!(refusal.contains(shape), "{refusal}");
}

#[test]
fn string_unmet_criteria_are_corrected_and_recorded() {
    git_fixture::isolated(
        module_path!(),
        "string_unmet_criteria_are_corrected_and_recorded",
        || {
            let refused = json!(["criterion 2: one host was unreadable"]);
            let first = json!({ "unmet_criteria": refused });
            let corrected = json!({ "unmet_criteria": [unmet(2)] });
            let run = run_implementer("unmet-corrected", &first, &corrected);

            assert_corrected(
                &run,
                "unmet_criteria",
                &refused,
                r#"[{"criterion": N, "status": "unmet"|"partial", "reason": ...}]"#,
            );
            assert_eq!(reported_unmet(&run), [2]);
        },
    );
}

fn owed_to_base_ci(base_ci: Value) -> Value {
    let mut entry = unmet(2);
    entry["owed_to"] = json!("base_ci");
    entry["base_ci"] = base_ci;
    entry
}

fn base_ci_tests(platform: &str, tests: &[&str]) -> Value {
    json!({"scope": "tests", "platform": platform, "tests": tests})
}

#[test]
fn a_base_ci_proof_is_recorded_and_a_faulty_one_is_corrected_or_refused() {
    git_fixture::isolated(
        module_path!(),
        "a_base_ci_proof_is_recorded_and_a_faulty_one_is_corrected_or_refused",
        || {
            let named = base_ci_tests("linux", &["orbit-core::runtime merged::named_test"]);
            for proof in [json!({"scope": "all"}), named.clone()] {
                let output = json!({"unmet_criteria": [owed_to_base_ci(proof.clone())]});
                let run = run_implementer("base-ci-stated", &output, &output);
                assert!(run.outcome.success, "{proof}: {:?}", run.outcome);
                assert_eq!(run.invocations, 1, "{proof}");
                let note: Value =
                    serde_json::from_str(run.history[0].note.as_deref().unwrap()).unwrap();
                assert_eq!(note["criteria"][0]["base_ci"], proof);
            }

            let mut other_kind = owed_to_base_ci(json!({"scope": "all"}));
            other_kind["owed_to"] = json!("required_checks");
            let unnamed = base_ci_tests("linux", &["orbit-core::runtime merged::other"]);
            for (faulty, says) in [
                (owed_to_base_ci(Value::Null), "without saying which proof"),
                (other_kind, "remove `base_ci`"),
                (
                    owed_to_base_ci(base_ci_tests("linux", &[])),
                    "at least one exact",
                ),
                (
                    owed_to_base_ci(base_ci_tests("linux", &["merged::named_test"])),
                    "at least one exact",
                ),
                (
                    owed_to_base_ci(base_ci_tests(
                        "macos",
                        &["orbit-core::runtime merged::named_test"],
                    )),
                    "expected `linux`",
                ),
                (
                    owed_to_base_ci(unnamed.clone()),
                    "no acceptance criterion names",
                ),
            ] {
                let output = json!({"unmet_criteria": [faulty]});
                let run = run_implementer("base-ci-faulty", &output, &output);
                assert!(!run.outcome.success, "{says}: {:?}", run.outcome);
                let message = run.outcome.message.as_deref().unwrap();
                assert!(
                    message.contains(orbit_types::workflow::CONTRACT_REFUSAL_MARKER)
                        && message.contains(says),
                    "{says}: {message}"
                );
                assert_eq!(run.invocations, 2, "{says}: asked once to correct it");
                assert_eq!(run.delivered, 0, "{says}");
                assert!(run.history.is_empty(), "{says}: {:?}", run.history);
            }

            // The one defect that needs the task is corrected in the same step.
            let refused = json!([owed_to_base_ci(unnamed)]);
            let run = run_implementer(
                "base-ci-corrected",
                &json!({"unmet_criteria": refused}),
                &json!({"unmet_criteria": [owed_to_base_ci(named)]}),
            );
            assert_corrected(&run, "unmet_criteria", &refused, "merged::other");
            assert_eq!(reported_unmet(&run), [2]);
        },
    );
}

#[test]
fn a_malformed_owed_criteria_list_is_corrected_and_admitted() {
    git_fixture::isolated(
        module_path!(),
        "a_malformed_owed_criteria_list_is_corrected_and_admitted",
        || {
            let refused = json!(["criterion 1 on host-a"]);
            let first = json!({ "owed_criteria": refused });
            let corrected = json!({ "owed_criteria": [owed(POST_DEPLOY_CRITERION)] });
            let run = run_implementer("owed-corrected", &first, &corrected);

            assert_corrected(
                &run,
                "owed_criteria",
                &refused,
                r#"[{"criterion": N, "host": ..., "command": ..., "target": ...}]"#,
            );
            assert_eq!(run.admitted, [POST_DEPLOY_CRITERION]);
            assert_eq!(
                run.outcome.pipeline["implement_one"]["owed_criteria"],
                corrected["owed_criteria"]
            );
        },
    );
}

#[test]
fn a_criteria_list_still_malformed_after_the_correction_is_refused_once() {
    git_fixture::isolated(
        module_path!(),
        "a_criteria_list_still_malformed_after_the_correction_is_refused_once",
        || {
            for (label, field, list, defect) in [
                (
                    "unmet-strings",
                    "unmet_criteria",
                    json!(["criterion 2"]),
                    "invalid type: string",
                ),
                ("unmet-zero", "unmet_criteria", json!([unmet(0)]), "1-based"),
                (
                    "unmet-repeated",
                    "unmet_criteria",
                    json!([unmet(2), unmet(2)]),
                    "names criterion 2 twice",
                ),
                (
                    "owed-strings",
                    "owed_criteria",
                    json!(["criterion 1"]),
                    "invalid type: string",
                ),
                (
                    "owed-repeated",
                    "owed_criteria",
                    json!([owed(1), owed(1)]),
                    "names criterion 1 twice",
                ),
            ] {
                let response = json!({ field: list });
                let run = run_implementer(label, &response, &response);

                assert!(!run.outcome.success, "{label}: {:?}", run.outcome);
                let message = run.outcome.message.as_deref().unwrap();
                assert!(
                    message.contains(orbit_types::workflow::CONTRACT_REFUSAL_MARKER)
                        && message.contains(defect),
                    "{label}: {message}"
                );
                assert_eq!(run.invocations, 2, "{label}: asked once");
                assert_eq!(run.side_effects, 1, "{label}");
                assert_eq!(run.delivered, 0, "{label}");
                assert_eq!(corrections(&run), [(field, "requested")], "{label}");
                assert!(run.history.is_empty(), "{label}: {:?}", run.history);
                assert!(run.admitted.is_empty(), "{label}: {:?}", run.admitted);
            }
        },
    );
}

#[test]
fn a_corrected_criteria_list_still_meets_the_admission_checks() {
    git_fixture::isolated(
        module_path!(),
        "a_corrected_criteria_list_still_meets_the_admission_checks",
        || {
            let unverified = json!([{
                "criterion": 2,
                "status": "partial",
                "reason": "the lane cannot nest Bubblewrap",
                "owed_to": "bubblewrap_tests",
                "bubblewrap_tests": ["orbit-exec::sandbox denies_network"],
            }]);
            for (label, field, list, refusal) in [
                (
                    "unverified-bubblewrap",
                    "unmet_criteria",
                    unverified,
                    "without a verified nested-sandbox deferral",
                ),
                (
                    "not-post-deploy",
                    "owed_criteria",
                    json!([owed(2)]),
                    "criterion 2 is not typed post_deploy",
                ),
            ] {
                let first = json!({ field: ["criterion 2"] });
                let run = run_implementer(label, &first, &json!({ field: list }));

                assert!(!run.outcome.success, "{label}: {:?}", run.outcome);
                let message = run.outcome.message.as_deref().unwrap();
                assert!(message.contains(refusal), "{label}: {message}");
                assert_eq!(run.invocations, 2, "{label}: asked once");
                assert_eq!(run.delivered, 0, "{label}");
                assert!(run.history.is_empty(), "{label}: {:?}", run.history);
                assert!(run.admitted.is_empty(), "{label}: {:?}", run.admitted);
            }
        },
    );
}

#[test]
fn a_blocked_failed_or_timed_out_response_is_never_corrected() {
    git_fixture::isolated(
        module_path!(),
        "a_blocked_failed_or_timed_out_response_is_never_corrected",
        || {
            let lists = json!({
                "unmet_criteria": ["criterion 2"],
                "owed_criteria": ["criterion 1"],
            });
            let mut blocked = lists.clone();
            blocked["blocker"] = json!({"kind": "missing_dependency", "evidence": "not landed"});
            let declared = |status: &str| {
                json!({
                    "schemaVersion": 1,
                    "status": status,
                    "result": lists,
                    "error": {"code": "gave_up", "message": "could not finish"},
                })
            };
            for (label, first) in [
                ("blocker", success_envelope(&blocked)),
                ("failed", declared("failed")),
                ("timeout", declared("timeout")),
            ] {
                let run = run_implementer_envelopes(label, &first, &first, 0);

                assert!(!run.outcome.success, "{label}: {:?}", run.outcome);
                assert_eq!(run.invocations, 1, "{label}");
                assert!(corrections(&run).is_empty(), "{label}");
                assert_eq!(run.delivered, 0, "{label}");
            }
        },
    );
}
