//! Exercise the rendered recovery envelope at the provider subprocess boundary.

use orbit_types::workflow::activity_job::{ActivityV2Spec, Provider};
use std::os::unix::fs::PermissionsExt;

use super::*;

struct AgentFixture {
    _root: tempfile::TempDir,
    assigned: std::path::PathBuf,
    host: RecoveryHost,
    job: JobV2,
}

#[test]
fn the_recovery_prompt_lists_only_the_steps_admitted_for_this_failure() {
    let root = tempfile::tempdir().unwrap();
    let root_path = root.path().canonicalize().unwrap();
    let primary = root_path.join("primary");
    let assigned = root_path.join("assigned");
    std::fs::create_dir_all(&primary).unwrap();
    crate::git_fixture::init(&primary);
    crate::git_fixture::run(
        &primary,
        &[
            "-c",
            "user.name=fixture",
            "-c",
            "user.email=fixture@orbit.invalid",
            "commit",
            "--allow-empty",
            "-m",
            "base",
        ],
    );
    crate::git_fixture::run(
        &primary,
        &[
            "worktree",
            "add",
            "--detach",
            assigned.to_str().unwrap(),
            "HEAD",
        ],
    );
    let cli = root_path.join("claude");
    // Claude receives the execution envelope on stdin. Capture
    // the actual provider input, then return a valid final-recovery response.
    std::fs::write(
        &cli,
        "#!/bin/sh\ncat > envelope.json\n\
         printf '%s\\n' '{\"schemaVersion\":1,\"status\":\"success\",\"result\":{\"decision\":\"resume\",\"step_id\":\"work\",\"rationale\":\"rerun the contract\",\"fault\":\"implementer\",\"fault_evidence\":\"run fixture: deliver failed on the candidate\"},\"error\":null}'\n",
    ).unwrap();
    std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut host = RecoveryHost::new([(
        "deliver",
        vec![Reply::Fail, Reply::Ok(json!({"delivered": true}))],
    )]);
    host.workspace_path = assigned.to_string_lossy().into_owned();
    host.primary_root = Some(primary);
    host.cli = Some(orbit_engine::ResolvedCliExecutor {
        command: cli.to_string_lossy().into_owned(),
        args: Vec::new(),
        inspection_args: None,
        image_input: None,
    });
    let mut job = pipeline(false);
    // Load the canonical activity rather than reproducing its instruction.
    let activity_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../orbit-core/assets/activities/final_recovery.yaml");
    let mut activity =
        load_activity_asset(&std::fs::read_to_string(activity_path).unwrap()).unwrap();
    let ActivityV2Spec::AgentLoop(spec) = &mut activity.spec.spec else {
        panic!("final recovery must dispatch an agent");
    };
    let instruction = spec
        .instruction
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    assert!(instruction.contains("the agent lane sandbox refuses nested Bubblewrap"));
    assert!(instruction.contains("the Linux owner runs each test natively at the candidate tree"));
    assert!(!instruction.contains("missing sandbox such as Bubblewrap"));
    spec.provider = Provider::Claude;
    spec.model = Some("fixture-model".to_string());
    spec.tools = Vec::new();
    spec.tool_disallow_list = None;
    spec.wall_clock_timeout_seconds = 30;
    job.final_recovery_activity = Some("final_recovery".to_string());
    job.resolved_final_recovery_activity = Some(activity.spec);

    let run = run(&job, &host, None);
    assert!(
        run.result.as_ref().is_ok_and(|outcome| outcome.success),
        "result: {:?}, recovery events: {:?}, applications: {:?}",
        run.result,
        run.details,
        host.applications()
    );
    assert_eq!(
        host.applications()[0].fault.judged_by.as_deref(),
        Some("claude")
    );
    let prompt = std::fs::read_to_string(assigned.join("envelope.json")).unwrap();
    let envelope: Value = serde_json::from_str(prompt.lines().last().unwrap()).unwrap();
    let allowed = json!(["work", "deliver"]);
    assert_eq!(envelope["input"]["allowed_resume_step_ids"], allowed);
    // The dynamic instruction ends in a JSON list. Parse that payload so
    // this checks the allowed targets, without pinning prompt prose.
    let instruction = envelope["instruction"].as_str().unwrap();
    let normalized = instruction.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(normalized.contains(concat!(
        "For a task tagged with a tag in `workflow.approval_hold_tags`, Orbit publishes ",
        "the execution summary in the pull request and may use it in the commit body."
    )));
    assert!(normalized.contains(concat!(
        "Agent-filled pull request sections are published too. In that text, name the ",
        "change made; keep details of the gap and its evidence on the task."
    )));
    assert!(!instruction.contains("agent_implement.yaml"));
    let (_, rendered_ids) = instruction.lines().last().unwrap().split_once(':').unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(rendered_ids.trim()).unwrap(),
        allowed
    );
    assert_eq!(
        host.actions(),
        ["setup", "work", "deliver", "work", "deliver"]
    );
}

#[test]
fn the_recovery_prompt_corrects_a_malformed_reply_once_without_repeating_work() {
    let root = tempfile::tempdir().unwrap();
    let root_path = root.path().canonicalize().unwrap();
    let primary = root_path.join("primary");
    let assigned = root_path.join("assigned");
    std::fs::create_dir_all(&primary).unwrap();
    crate::git_fixture::init(&primary);
    crate::git_fixture::run(
        &primary,
        &[
            "-c",
            "user.name=fixture",
            "-c",
            "user.email=fixture@orbit.invalid",
            "commit",
            "--allow-empty",
            "-m",
            "base",
        ],
    );
    crate::git_fixture::run(
        &primary,
        &[
            "worktree",
            "add",
            "--detach",
            assigned.to_str().unwrap(),
            "HEAD",
        ],
    );
    let cli = root_path.join("claude");
    std::fs::write(
        &cli,
        r#"#!/bin/sh
state="$PWD"
n=0
if [ -f "$state/count" ]; then n=$(cat "$state/count"); fi
n=$((n + 1))
echo "$n" > "$state/count"
cat > "$state/envelope-$n.json"
if grep -q '"contract_correction":' "$state/envelope-$n.json"; then
  printf '%s\n' '{"schemaVersion":1,"status":"success","result":{"decision":"resume","step_id":"work","rationale":"rerun the contract","fault":"implementer","fault_evidence":"run fixture: deliver failed on the candidate"},"error":null}'
else
  echo "repair-work" >> "$state/side-effect.log"
  printf '%s\n' '{"schemaVersion":1,"status":"success","result":{"decision":"resume","rationale":"rerun the contract","fault":"implementer","fault_evidence":"run fixture: deliver failed on the candidate","repair_evidence":{"execution_summary":"Outcome: success\nrepaired once"}},"error":null}'
fi
"#,
    )
    .unwrap();
    std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut host = RecoveryHost::new([(
        "deliver",
        vec![Reply::Fail, Reply::Ok(json!({"delivered": true}))],
    )]);
    host.workspace_path = assigned.to_string_lossy().into_owned();
    host.primary_root = Some(primary);
    host.cli = Some(orbit_engine::ResolvedCliExecutor {
        command: cli.to_string_lossy().into_owned(),
        args: Vec::new(),
        inspection_args: None,
        image_input: None,
    });
    let mut job = pipeline(false);
    let activity_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../orbit-core/assets/activities/final_recovery.yaml");
    let mut activity =
        load_activity_asset(&std::fs::read_to_string(activity_path).unwrap()).unwrap();
    let ActivityV2Spec::AgentLoop(spec) = &mut activity.spec.spec else {
        panic!("final recovery must dispatch an agent");
    };
    spec.provider = Provider::Claude;
    spec.model = Some("fixture-model".to_string());
    spec.tools = Vec::new();
    spec.tool_disallow_list = None;
    spec.wall_clock_timeout_seconds = 30;
    job.final_recovery_activity = Some("final_recovery".to_string());
    job.resolved_final_recovery_activity = Some(activity.spec);

    let run = run(&job, &host, None);
    assert!(
        run.result.as_ref().is_ok_and(|outcome| outcome.success),
        "result: {:?}, recovery events: {:?}, applications: {:?}",
        run.result,
        run.details,
        host.applications()
    );
    assert_eq!(
        std::fs::read_to_string(assigned.join("count"))
            .unwrap()
            .trim(),
        "2"
    );
    assert_eq!(
        std::fs::read_to_string(assigned.join("side-effect.log"))
            .unwrap()
            .lines()
            .count(),
        1,
        "correction turn must not repeat repair work"
    );
    let prompt = std::fs::read_to_string(assigned.join("envelope-2.json")).unwrap();
    let envelope: Value = serde_json::from_str(prompt.lines().last().unwrap()).unwrap();
    let correction = &envelope["input"]["contract_correction"];
    assert_eq!(correction["field"], "step_id");
    assert!(
        correction["refusal"]
            .as_str()
            .unwrap()
            .contains("missing field `step_id`"),
        "{correction}"
    );
    assert!(
        correction["refused_value"].get("repair_evidence").is_none(),
        "{correction}"
    );
    let instruction = envelope["instruction"].as_str().unwrap();
    assert!(instruction.contains("Contract correction"));
    assert!(instruction.contains("do not inspect, edit, validate or file anything again"));
    assert!(!instruction.contains("the agent lane sandbox refuses nested Bubblewrap"));
    assert!(!instruction.contains("Hard rules"));
    assert!(!instruction.contains("agent_implement.yaml"));
    let (_, rendered_ids) = instruction.lines().last().unwrap().split_once(':').unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(rendered_ids.trim()).unwrap(),
        json!(["work", "deliver"])
    );
    assert_eq!(
        run.corrections,
        [(
            "final_recovery".to_string(),
            "step_id".to_string(),
            "requested".to_string(),
        )]
    );
    assert_eq!(
        host.traces.lock().unwrap().as_slice(),
        [
            ("final_recovery".to_string(), false),
            ("final_recovery".to_string(), true),
        ],
        "each invocation trace is persisted once"
    );
    assert_eq!(
        host.persisted_evidence.lock().unwrap().as_slice(),
        [json!({"execution_summary": "Outcome: success\nrepaired once"})]
    );
    assert_eq!(
        host.actions(),
        ["setup", "work", "deliver", "work", "deliver"]
    );
}

fn agent_recovery_fixture(
    activity_name: &str,
    activity: ActivityV2,
    deliver_replies: Vec<Reply>,
    script_body: &str,
) -> AgentFixture {
    let root = tempfile::tempdir().unwrap();
    let root_path = root.path().canonicalize().unwrap();
    let primary = root_path.join("primary");
    let assigned = root_path.join("assigned");
    std::fs::create_dir_all(&primary).unwrap();
    crate::git_fixture::init(&primary);
    crate::git_fixture::run(
        &primary,
        &[
            "-c",
            "user.name=fixture",
            "-c",
            "user.email=fixture@orbit.invalid",
            "commit",
            "--allow-empty",
            "-m",
            "base",
        ],
    );
    crate::git_fixture::run(
        &primary,
        &[
            "worktree",
            "add",
            "--detach",
            assigned.to_str().unwrap(),
            "HEAD",
        ],
    );
    let cli = root_path.join("claude");
    std::fs::write(&cli, script_body).unwrap();
    std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut host = RecoveryHost::new([("deliver", deliver_replies)]);
    host.workspace_path = assigned.to_string_lossy().into_owned();
    host.primary_root = Some(primary);
    host.cli = Some(orbit_engine::ResolvedCliExecutor {
        command: cli.to_string_lossy().into_owned(),
        args: Vec::new(),
        inspection_args: None,
        image_input: None,
    });
    let mut job = pipeline(false);
    job.final_recovery_activity = Some(activity_name.to_string());
    job.resolved_final_recovery_activity = Some(activity);
    AgentFixture {
        _root: root,
        assigned,
        host,
        job,
    }
}

fn custom_agent_activity(name: &str, instruction: &str) -> ActivityV2 {
    let asset = json!({
        "schemaVersion": 2,
        "kind": "Activity",
        "metadata": { "name": name },
        "spec": {
            "type": "agent_loop",
            "description": "custom final recovery fixture",
            "instruction": instruction,
            "provider": "claude",
            "model": "fixture-model",
            "tools": [],
            "wall_clock_timeout_seconds": 30,
            "steering_guidance": true,
            "steering_instruction": "CUSTOM_STEERING_PARAGRAPH",
            "provider_denial_guidance": true,
            "fleet_notices": "read",
        },
    });
    load_activity_asset(&asset.to_string())
        .expect("custom agent activity loads")
        .spec
}

#[test]
fn a_custom_agent_hook_gets_response_only_contract_correction() {
    let fixture = agent_recovery_fixture(
        "custom_recovery",
        custom_agent_activity(
            "custom_recovery",
            "CUSTOM_RECOVERY_INITIAL_PROCEDURE_ONLY: inspect and repair the failure.",
        ),
        vec![Reply::Fail, Reply::Ok(json!({"delivered": true}))],
        r#"#!/bin/sh
state="$PWD"
n=0
if [ -f "$state/count" ]; then n=$(cat "$state/count"); fi
n=$((n + 1))
echo "$n" > "$state/count"
cat > "$state/envelope-$n.json"
if grep -q '"contract_correction":' "$state/envelope-$n.json"; then
  printf '%s\n' '{"schemaVersion":1,"status":"success","result":{"decision":"resume","step_id":"work","rationale":"rerun the contract","fault":"implementer","fault_evidence":"run fixture: deliver failed on the candidate"},"error":null}'
else
  echo "repair-work" >> "$state/side-effect.log"
  printf '%s\n' '{"schemaVersion":1,"status":"success","result":{"decision":"resume","rationale":"rerun the contract","fault":"implementer","fault_evidence":"run fixture: deliver failed on the candidate","repair_evidence":{"execution_summary":"Outcome: success\ncustom repaired once"}},"error":null}'
fi
"#,
    );

    let observed = run(&fixture.job, &fixture.host, None);
    assert!(
        observed
            .result
            .as_ref()
            .is_ok_and(|outcome| outcome.success),
        "result: {:?}, details: {:?}, apps: {:?}",
        observed.result,
        observed.details,
        fixture.host.applications()
    );
    assert_eq!(
        std::fs::read_to_string(fixture.assigned.join("count"))
            .unwrap()
            .trim(),
        "2"
    );
    assert_eq!(
        std::fs::read_to_string(fixture.assigned.join("side-effect.log"))
            .unwrap()
            .lines()
            .count(),
        1,
        "correction turn must not repeat repair work"
    );
    let first_prompt = std::fs::read_to_string(fixture.assigned.join("envelope-1.json")).unwrap();
    let first_envelope: Value = serde_json::from_str(first_prompt.lines().last().unwrap()).unwrap();
    assert!(
        first_envelope["instruction"]
            .as_str()
            .unwrap()
            .contains("CUSTOM_RECOVERY_INITIAL_PROCEDURE_ONLY")
    );
    let second_prompt = std::fs::read_to_string(fixture.assigned.join("envelope-2.json")).unwrap();
    let second_envelope: Value =
        serde_json::from_str(second_prompt.lines().last().unwrap()).unwrap();
    let correction_instruction = second_envelope["instruction"].as_str().unwrap();
    assert!(correction_instruction.contains("Contract correction"));
    assert!(
        correction_instruction.contains("do not inspect, edit, validate or file anything again")
    );
    assert!(!correction_instruction.contains("CUSTOM_RECOVERY_INITIAL_PROCEDURE_ONLY"));
    assert!(!correction_instruction.contains("CUSTOM_STEERING_PARAGRAPH"));
    assert!(!correction_instruction.contains("provider CLI permission denial"));
    let (_, rendered_ids) = correction_instruction
        .lines()
        .last()
        .unwrap()
        .split_once(':')
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(rendered_ids.trim()).unwrap(),
        json!(["work", "deliver"])
    );
    assert_eq!(
        observed.corrections,
        [(
            "custom_recovery".to_string(),
            "step_id".to_string(),
            "requested".to_string(),
        )]
    );
    assert_eq!(
        fixture.host.traces.lock().unwrap().as_slice(),
        [
            ("custom_recovery".to_string(), false),
            ("custom_recovery".to_string(), true),
        ]
    );
    assert_eq!(
        fixture.host.persisted_evidence.lock().unwrap().as_slice(),
        [json!({"execution_summary": "Outcome: success\ncustom repaired once"})]
    );
    assert_eq!(
        fixture.host.actions(),
        ["setup", "work", "deliver", "work", "deliver"]
    );
}

#[test]
fn agent_contract_correction_handles_evidence_and_refusals() {
    let run_scripted = |first_result: Value,
                        second_result: Option<Value>,
                        deliver: Vec<Reply>,
                        terminal_after_first: bool| {
        let first_env = json!({
            "schemaVersion": 1,
            "status": "success",
            "result": first_result,
            "error": null,
        })
        .to_string();
        let script = match second_result {
            Some(second) => {
                let second_env = json!({
                    "schemaVersion": 1,
                    "status": "success",
                    "result": second,
                    "error": null,
                })
                .to_string();
                format!(
                    "#!/bin/sh\nstate=\"$PWD\"\nn=0\nif [ -f \"$state/count\" ]; then n=$(cat \"$state/count\"); fi\nn=$((n + 1))\necho \"$n\" > \"$state/count\"\ncat > \"$state/envelope-$n.json\"\nif [ \"$n\" -eq 1 ]; then\n  printf '%s\\n' '{}'\nelse\n  printf '%s\\n' '{}'\nfi\n",
                    first_env.replace('\'', "'\\''"),
                    second_env.replace('\'', "'\\''"),
                )
            }
            None => format!(
                "#!/bin/sh\nstate=\"$PWD\"\nn=0\nif [ -f \"$state/count\" ]; then n=$(cat \"$state/count\"); fi\nn=$((n + 1))\necho \"$n\" > \"$state/count\"\ncat > \"$state/envelope-$n.json\"\nprintf '%s\\n' '{}'\n",
                first_env.replace('\'', "'\\''"),
            ),
        };
        let mut fixture = agent_recovery_fixture(
            "custom_recovery",
            custom_agent_activity("custom_recovery", "CUSTOM_INITIAL"),
            deliver,
            &script,
        );
        if terminal_after_first {
            fixture.host.terminal_after_decide = Some((1, JobRunState::Cancelled));
        }
        let observed = run(&fixture.job, &fixture.host, None);
        let count: usize = std::fs::read_to_string(fixture.assigned.join("count"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let second_envelope = std::fs::read_to_string(fixture.assigned.join("envelope-2.json"))
            .ok()
            .map(|text| serde_json::from_str::<Value>(text.lines().last().unwrap()).unwrap());
        (fixture.host, observed, count, second_envelope)
    };

    // 1. Resume with repair_evidence missing step_id: echoed, omitted, and
    // large evidence held outside refused_value.
    let large_summary = format!("Outcome: success\n{}", "x".repeat(6 * 1024));
    for (case, first_evidence, second_evidence) in [
        (
            "echoes evidence",
            json!({ "execution_summary": "Outcome: success\nfirst summary" }),
            Some(json!({ "execution_summary": "Outcome: success\ncorrected summary" })),
        ),
        (
            "omits evidence",
            json!({ "execution_summary": "Outcome: success\nkept from first reply" }),
            None,
        ),
        (
            "large evidence held outside refused_value",
            json!({ "execution_summary": large_summary }),
            None,
        ),
    ] {
        let first_payload = json!({
            "decision": "resume",
            "rationale": "repaired the failing check",
            "fault": "implementer",
            "fault_evidence": FAULT_EVIDENCE,
        });
        let mut first = first_payload.clone();
        first["repair_evidence"] = first_evidence.clone();
        let mut second = json!({
            "decision": "resume",
            "step_id": "work",
            "rationale": "repaired the failing check",
            "fault": "implementer",
            "fault_evidence": FAULT_EVIDENCE,
        });
        let expected_evidence = second_evidence.clone().unwrap_or(first_evidence);
        if let Some(evidence) = second_evidence {
            second["repair_evidence"] = evidence;
        }
        let (host, observed, count, second_envelope) = run_scripted(
            first,
            Some(second),
            vec![Reply::Fail, Reply::Ok(json!({ "delivered": true }))],
            false,
        );
        assert!(observed.result.expect(case).success, "{case}");
        assert_eq!(count, 2, "{case}");
        let correction = &second_envelope.unwrap()["input"]["contract_correction"];
        assert_eq!(correction["field"], "step_id", "{case}");
        assert_eq!(correction["refused_value"], first_payload, "{case}");
        assert_eq!(
            host.persisted_evidence.lock().unwrap().as_slice(),
            std::slice::from_ref(&expected_evidence),
            "{case}"
        );
    }

    // A credential-shaped unknown member must not cross the provider or audit
    // boundary, including when the refused reply exceeds the diagnostic budget.
    let credential = format!("{}{}", "ghp_", "A".repeat(36));
    for oversized in [false, true] {
        let mut first = json!({
            "decision": "resume", "step_id": "work", "rationale": "safe context",
            "fault": "implementer", "fault_evidence": FAULT_EVIDENCE,
        });
        first["extra"] = json!({ &credential: if oversized {
            "x".repeat(6000)
        } else {
            "safe".into()
        }});
        let second = json!({
            "decision": "resume", "step_id": "work", "rationale": "safe context",
            "fault": "implementer", "fault_evidence": FAULT_EVIDENCE,
        });
        let (_, observed, count, envelope) = run_scripted(
            first,
            Some(second),
            vec![Reply::Fail, Reply::Ok(json!({"delivered": true}))],
            false,
        );
        assert!(observed.result.is_ok());
        assert_eq!(count, 2);
        let correction = &envelope.unwrap()["input"]["contract_correction"];
        assert!(!correction.to_string().contains(&credential));
        assert!(!observed.corrections[0].1.contains(&credential));
        assert!(correction["refusal"].as_str().unwrap().len() <= 4096);
        if !oversized {
            assert_eq!(correction["refused_value"]["decision"], "resume");
            assert_eq!(correction["refused_value"]["step_id"], "work");
        }
    }

    // 2. Malformed reply without repair_evidence gets one correction turn.
    let first = json!({ "decision": "requeue", "reason": "the task was clarified" });
    let second = json!({
        "decision": "requeue",
        "reason": "the task was clarified",
        "fault": "specification",
        "fault_evidence": "task comments updated the requirement",
    });
    let (host, observed, count, second_envelope) =
        run_scripted(first.clone(), Some(second), vec![Reply::Fail], false);
    assert!(observed.result.is_err());
    assert_eq!(count, 2);
    assert_eq!(
        second_envelope.unwrap()["input"]["contract_correction"]["refused_value"],
        first
    );
    assert_eq!(observed.corrections[0].1, "fault");
    assert!(matches!(
        first_application(&host).decision,
        FinalRecoveryDecision::Requeue { .. }
    ));

    // 3. Non-resume reply carrying repair_evidence on the first turn is refused immediately.
    let (host, observed, count, _) = run_scripted(
        json!({
            "decision": "escalate",
            "fault": "implementer",
            "fault_evidence": FAULT_EVIDENCE,
            "diagnosis": "cannot continue",
            "human_action": "look at the run",
            "act": "reversible",
            "repair_evidence": { "execution_summary": "Outcome: success\nshould not persist" },
        }),
        None,
        vec![Reply::Fail],
        false,
    );
    assert!(observed.result.is_err());
    assert_eq!(count, 1);
    assert!(observed.corrections.is_empty());
    assert!(host.persisted_evidence.lock().unwrap().is_empty());

    // A malformed non-resume cannot lend its evidence to a corrected resume.
    let (host, observed, count, _) = run_scripted(
        json!({
            "decision": "requeue", "reason": "retry later",
            "repair_evidence": { "execution_summary": "must not persist" },
        }),
        Some(json!({
            "decision": "resume", "step_id": "work", "rationale": "retry",
            "fault": "implementer", "fault_evidence": FAULT_EVIDENCE,
        })),
        vec![Reply::Fail, Reply::Ok(json!({ "delivered": true }))],
        false,
    );
    assert!(observed.result.is_err());
    assert_eq!(count, 1);
    assert!(host.persisted_evidence.lock().unwrap().is_empty());

    // 4. Correction returning non-resume with repair_evidence is refused and persists no evidence.
    let (host, observed, count, _) = run_scripted(
        json!({
            "decision": "resume",
            "rationale": "missing step_id",
            "fault": "implementer",
            "fault_evidence": FAULT_EVIDENCE,
            "repair_evidence": { "execution_summary": "Outcome: success\nfirst" },
        }),
        Some(json!({
            "decision": "escalate",
            "fault": "implementer",
            "fault_evidence": FAULT_EVIDENCE,
            "diagnosis": "cannot continue",
            "human_action": "look at the run",
            "act": "reversible",
            "repair_evidence": { "execution_summary": "Outcome: success\nsecond" },
        })),
        vec![Reply::Fail],
        false,
    );
    assert!(observed.result.is_err());
    assert_eq!(count, 2);
    assert_eq!(observed.corrections.len(), 1);
    assert!(host.persisted_evidence.lock().unwrap().is_empty());
    let FinalRecoveryDecision::Escalate { diagnosis, .. } = first_application(&host).decision
    else {
        panic!("expected escalation");
    };
    assert!(diagnosis.contains("missing field `step_id`"), "{diagnosis}");
    assert!(
        diagnosis.contains("evidence handoff requires a repair resume decision"),
        "{diagnosis}"
    );

    // 5. Correction returning a resume outside allowed_resume_step_ids
    // escalates without persisting evidence.
    let (host, observed, count, _) = run_scripted(
        json!({
            "decision": "resume",
            "rationale": "missing step_id",
            "fault": "implementer",
            "fault_evidence": FAULT_EVIDENCE,
            "repair_evidence": { "execution_summary": "Outcome: success\nheld" },
        }),
        Some(json!({
            "decision": "resume",
            "step_id": "setup",
            "rationale": "wrong step",
            "fault": "implementer",
            "fault_evidence": FAULT_EVIDENCE,
        })),
        vec![Reply::Fail],
        false,
    );
    assert!(observed.result.is_err());
    assert_eq!(count, 2);
    assert_eq!(observed.corrections.len(), 1);
    assert!(host.persisted_evidence.lock().unwrap().is_empty());
    assert_eq!(first_application(&host).resume_step_index, None);

    // 6. Run becoming terminal during the first malformed dispatch skips correction.
    let (host, observed, count, _) = run_scripted(
        json!({
            "decision": "resume",
            "rationale": "missing step_id",
            "fault": "implementer",
            "fault_evidence": FAULT_EVIDENCE,
            "repair_evidence": { "execution_summary": "Outcome: success\nheld" },
        }),
        Some(json!({
            "decision": "resume",
            "step_id": "work",
            "rationale": "too late",
            "fault": "implementer",
            "fault_evidence": FAULT_EVIDENCE,
        })),
        vec![Reply::Fail],
        true,
    );
    assert!(observed.result.is_err());
    assert_eq!(count, 1);
    assert!(observed.corrections.is_empty());
    assert!(host.persisted_evidence.lock().unwrap().is_empty());
    assert!(host.applications().is_empty());

    // 7. Failed CLI dispatch is never corrected.
    let fixture = agent_recovery_fixture(
        "custom_recovery",
        custom_agent_activity("custom_recovery", "CUSTOM_INITIAL"),
        vec![Reply::Fail],
        "#!/bin/sh\nstate=\"$PWD\"\nn=0\nif [ -f \"$state/count\" ]; then n=$(cat \"$state/count\"); fi\nn=$((n + 1))\necho \"$n\" > \"$state/count\"\ncat > /dev/null\nexit 1\n",
    );
    let observed = run(&fixture.job, &fixture.host, None);
    assert!(observed.result.is_err());
    assert_eq!(
        std::fs::read_to_string(fixture.assigned.join("count"))
            .unwrap()
            .trim(),
        "1"
    );
    assert!(observed.corrections.is_empty());
}
