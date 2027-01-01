//! Deferred sandbox validation records and the gate summaries they name.

use super::*;

pub(super) fn deferral_handoff(fx: &Fixture, record: &Value) -> Value {
    json!({"summary": "done", "deferred_sandbox_validation": handoff_for(fx, record)})
}

pub(super) fn claim_deferral_input(fx: &Fixture, record: Value) -> Value {
    let mut input = fx.claim_input();
    input["implementation"] = json!({"deferred_sandbox_validation": record});
    input
}

/// Replay the deferred gate before publication and pin the native pass: the pending validation
/// replays exactly the gate once, the pin runs nothing, and the pin fields are removed from `input`
/// afterwards.
pub(super) fn claim_replay_pinned(
    host: &DeliveryHost,
    input: &mut Value,
    gate: &Gate,
    case: &str,
) -> Value {
    let before = gate.runs();
    let pending = claim_ok(host, input);
    assert_eq!(pending["replayed"], json!([gate.command()]), "{case}");
    assert_eq!(gate.runs(), before + 1, "{case}");
    (input["pull_request"], input["prevalidated"]) = (json!(PR_NUMBER), pending.clone());
    let pinned = claim_ok(host, input);
    assert_eq!(pinned["validation"].as_array().unwrap().len(), 2, "{case}");
    assert_eq!(gate.runs(), before + 1, "{case}: the pin runs nothing");
    rm_key(input, "pull_request");
    rm_key(input, "prevalidated");
    pending
}

pub(super) fn attach_deferred(host: &DeliveryHost, record: &Value) {
    let body = json!({"schema_version": 1, "run_id": RUN_ID, "deferred": record});
    let bytes = serde_json::to_vec(&body).unwrap();
    ReviewGate::attach_task_validation_log(host, TASK_ID, RUN_ID, DEFERRED_SANDBOX_ARTIFACT, bytes)
        .unwrap();
}

/// Write the summary of the gate run `record` describes, as `make ci-test-affected` writes it, and
/// return the handoff that names it [ORB-15516].
pub(super) fn handoff_for(fx: &Fixture, record: &Value) -> Value {
    let mut summary = record.clone();
    rm_key(&mut summary, "probe");
    rm_key(&mut summary, "other_probes");
    summary["schema_version"] = json!(1);
    summary["selection"] = json!({"packages": ["fixture"]});
    let path = fx.repo.join(GATE_SUMMARY);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, serde_json::to_vec(&summary).unwrap()).unwrap();
    let exclude = fx.repo.join(".git/info/exclude");
    fs::create_dir_all(exclude.parent().unwrap()).unwrap();
    let excluded = fs::read_to_string(&exclude).unwrap_or_default();
    if !excluded.lines().any(|line| line == "/.orbit/") {
        fs::write(&exclude, format!("{excluded}/.orbit/\n")).unwrap();
    }
    json!({"summary": GATE_SUMMARY})
}

pub(super) fn probe(command: &str, exit_code: i64, output: &str) -> Value {
    json!({"command": command, "exit_code": exit_code, "output": output})
}

pub(super) fn deferral_with(
    fx: &Fixture,
    cmd: &str,
    tests: u64,
    notices: Value,
    prb: Value,
) -> Value {
    json!({
        "command": cmd, "exit_code": 0, "tests_run": tests,
        "base": fx.base_sha, "notices": notices, "probe": prb,
    })
}

/// The accepted macOS record for this run's gate and base [ORB-15409].
pub(super) fn seatbelt_deferral(fx: &Fixture, cmd: &str) -> Value {
    let prb = probe(
        SEATBELT_APPLY_PROBE,
        71,
        "sandbox-exec: sandbox_apply: Operation not permitted",
    );
    deferral_with(fx, cmd, 1650, json!([seatbelt_notice()]), prb)
}

/// The accepted macOS claimed-leaf record for ps-denied tests [ORB-15587].
pub(super) fn ps_deferral(fx: &Fixture, cmd: &str) -> Value {
    let err = "sandbox-exec: execvp() of '/bin/ps' failed: Operation not permitted";
    deferral_with(
        fx,
        cmd,
        1650,
        json!([ps_notice()]),
        probe(PS_EXEC_PROBE, 71, err),
    )
}

/// The accepted broad-gate record printing both sandboxes' notices [ORB-15692].
pub(super) fn mixed_deferral(fx: &Fixture, cmd: &str) -> Value {
    let mut rec = seatbelt_deferral(fx, cmd);
    rec["notices"] = json!([seatbelt_notice(), ps_notice(), seatbelt_notice()]);
    rec["other_probes"] = json!([ps_deferral(fx, cmd)["probe"].clone()]);
    rec
}

pub(super) fn deferral(fx: &Fixture, cmd: &str) -> Value {
    let prb = probe(
        BUBBLEWRAP_NAMESPACE_PROBE,
        1,
        "bwrap: No permissions to create new namespace",
    );
    deferral_with(fx, cmd, 2164, json!([bwrap_notice()]), prb)
}
