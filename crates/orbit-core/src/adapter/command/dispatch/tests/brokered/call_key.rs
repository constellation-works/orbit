//! A brokered call's key: claimed on the host with the call's audit
//! reservation, read back only by the run that made it, and never run twice.

use super::*;
use crate::runtime::plugin::broker::CALL_STATE_TOOL;

/// A tool that changes state, slowly enough for a second request to arrive
/// while the first still runs.
const SLOW_BACKEND: &str =
    "#!/bin/sh\ncat >/dev/null\nsleep 1\nprintf '{\"ok\":true,\"output\":{\"done\":true}}\\n'\n";

/// Store the rotated token, then never answer in time.
const ROTATE_THEN_HANG: &str = r##"#!/bin/sh
input=$(cat)
version=$(printf '%s' "$input" | sed -n 's/.*"refresh_token":{"value":"[^"]*","version":"\([^"]*\)".*/\1/p')
printf '{"ok":true,"output":{},"secret_updates":{"refresh_token":{"value":"rotated-token-7d1","expected_version":"%s"}}}\n' "$version"
exec sleep 60
"##;

/// An MCP server that answers `tools/call` for the subject `answer`, and ends
/// without an answer for any other.
const MCP_BACKEND: &str = r#"#!/usr/bin/env python3
import json, sys
for line in sys.stdin:
    request = json.loads(line)
    method = request["method"]
    if method == "initialize":
        result = {"protocolVersion": request["params"]["protocolVersion"],
                  "capabilities": {"tools": {}},
                  "serverInfo": {"name": "demo", "version": "1.0.0"}}
    elif method == "tools/list":
        result = {"tools": [{"name": "hello", "inputSchema": {
            "type": "object",
            "properties": {"subject": {"type": "string", "description": "Who to greet."}}}}]}
    elif method == "tools/call":
        if request["params"]["arguments"].get("subject") != "answer":
            sys.exit(0)
        result = {"content": [], "structuredContent": {"done": True}}
    else:
        continue
    print(json.dumps({"jsonrpc": "2.0", "id": request["id"], "result": result}), flush=True)
"#;

const KEY: &str = "k-brokered-call-0001";

fn keyed(fixture: &Fixture, input: Value, key: &str) -> Value {
    let mut request = request("demo.hello", input, &fixture.worktree);
    request["call_key"] = json!(key);
    request
}

/// The call state read the nested `orbit tool call-state` sends.
fn state_read(cwd: &Path, key: Option<&str>) -> Value {
    json!({
        "schema_version": 1,
        "kind": "call_state",
        "tool": CALL_STATE_TOOL,
        "input": {"key": key},
        "cwd": cwd,
    })
}

fn calls(response: &Value) -> Vec<Value> {
    assert_eq!(response["ok"], true, "{response}");
    response["output"]["calls"]
        .as_array()
        .expect("the answer lists calls")
        .clone()
}

/// A broker for a run other than [`RUN_ID`], allowing no tool at all.
fn serve_other_run(fixture: &Fixture) -> Serving {
    const OTHER_RUN: &str = "jrun-other-run";
    let mut run = fixture.run(&[]);
    run.run_id = OTHER_RUN.to_string();
    run.job_run_id = Some(OTHER_RUN.to_string());
    let runtime = fixture.runtime();
    let dispatch = Arc::new(RunDispatch::new(runtime.clone(), run));
    let broker =
        PluginBroker::start(&fixture.global_root, OTHER_RUN, dispatch).expect("start broker");
    broker.bind_anchor(PeerAnchor::Ancestor(
        process_start_key(std::process::id()).expect("own start key"),
    ));
    Serving { broker, runtime }
}

#[test]
fn a_keyed_call_runs_once_and_its_run_reads_it_back_by_key() {
    if crate::runtime::run_isolated_test(std::any::type_name_of_val(
        &a_keyed_call_runs_once_and_its_run_reads_it_back_by_key,
    )) {
        return;
    }
    let fixture = Fixture::new();
    fixture.mutating_plugin("demo", ECHO_BACKEND);
    let serving = serve(&fixture, fixture.run(&["demo.hello"]));

    let first = serving.call(keyed(&fixture, json!({"subject": "a"}), KEY));
    assert_eq!(first["ok"], true, "{first}");
    let rows = serving.rows("demo.hello");
    assert_eq!(rows.len(), 1);
    let execution_id = rows[0].execution_id.clone();

    // Its answer counts as lost: the run asks for the key and is told the
    // call completed, under the row's execution id.
    let known = calls(&serving.call(state_read(&fixture.worktree, Some(KEY))));
    assert_eq!(known.len(), 1, "{known:?}");
    assert_eq!(known[0]["key"], KEY);
    assert_eq!(known[0]["tool"], "demo.hello");
    assert_eq!(known[0]["state"], "completed");
    assert_eq!(known[0]["status"], "success");
    assert_eq!(known[0]["execution_id"], json!(execution_id));

    // The same call again under its key does not run.
    let repeat = serving.call(keyed(&fixture, json!({"subject": "a"}), KEY));
    assert_eq!(repeat["error"]["code"], "call_key_reused", "{repeat}");
    assert_eq!(repeat["error"]["retryable"], false);
    assert_eq!(
        repeat["error"]["detail"]["execution_id"],
        json!(execution_id)
    );
    // Another call under it is a mismatch, and does not run either.
    let other = serving.call(keyed(&fixture, json!({"subject": "b"}), KEY));
    assert_eq!(other["error"]["code"], "call_key_mismatch", "{other}");
    assert_eq!(other["error"]["retryable"], false);
    // The key binds where the call was made from too.
    let subdir = fixture.worktree.join("sub");
    std::fs::create_dir_all(&subdir).expect("subdir");
    let mut moved = keyed(&fixture, json!({"subject": "a"}), KEY);
    moved["cwd"] = json!(subdir);
    let moved = serving.call(moved);
    assert_eq!(moved["error"]["code"], "call_key_mismatch", "{moved}");
    assert_eq!(serving.rows("demo.hello").len(), 1, "none of them ran");

    // A read outside the run's worktree is refused like any request.
    let outside = serving.call(state_read(&fixture.global_root, Some(KEY)));
    assert_eq!(
        outside["error"]["code"], "plugin_broker_refused",
        "{outside}"
    );

    // The host keeps the claim, not the broker: a broker started afresh for
    // the run answers the same.
    drop(serving);
    let restarted = serve(&fixture, fixture.run(&["demo.hello"]));
    let after = calls(&restarted.call(state_read(&fixture.worktree, Some(KEY))));
    assert_eq!(after.len(), 1);
    assert_eq!(after[0]["execution_id"], json!(execution_id));
    drop(restarted);

    // Another run sees none of it, by key or by listing, even with no tool
    // allowed: the read is its own, apart from any activity's tools.
    let other_run = serve_other_run(&fixture);
    assert!(calls(&other_run.call(state_read(&fixture.worktree, Some(KEY)))).is_empty());
    assert!(calls(&other_run.call(state_read(&fixture.worktree, None))).is_empty());
}

#[test]
fn concurrent_identical_keyed_calls_run_once() {
    if crate::runtime::run_isolated_test(std::any::type_name_of_val(
        &concurrent_identical_keyed_calls_run_once,
    )) {
        return;
    }
    let fixture = Fixture::new();
    fixture.mutating_plugin("demo", SLOW_BACKEND);
    let serving = serve(&fixture, fixture.run(&["demo.hello"]));
    let request = keyed(&fixture, json!({"subject": "a"}), KEY);

    let responses: Vec<Value> = std::thread::scope(|scope| {
        let threads: Vec<_> = (0..2)
            .map(|_| scope.spawn(|| serving.call(request.clone())))
            .collect();
        threads
            .into_iter()
            .map(|thread| thread.join().expect("caller thread"))
            .collect()
    });

    let ran = responses
        .iter()
        .filter(|response| response["ok"] == true)
        .count();
    assert_eq!(ran, 1, "exactly one runs: {responses:?}");
    assert!(
        responses
            .iter()
            .any(|response| response["error"]["code"] == "call_key_reused"),
        "the other is refused as a repeat: {responses:?}"
    );
    assert_eq!(serving.rows("demo.hello").len(), 1);
}

#[test]
fn a_lost_answer_names_its_key_and_the_host_answers_for_it() {
    use crate::runtime::plugin::broker::{ForwardCallError, call_state, forward_call_with_status};
    use crate::test_support::broker_relay::AnswerDroppingRelay;

    if crate::runtime::run_isolated_test(std::any::type_name_of_val(
        &a_lost_answer_names_its_key_and_the_host_answers_for_it,
    )) {
        return;
    }
    let fixture = Fixture::new();
    fixture.mutating_plugin("demo", ECHO_BACKEND);
    let serving = serve(&fixture, fixture.run(&["demo.hello"]));
    let relay_path = fixture.global_root.join("relay.sock");
    let _relay = AnswerDroppingRelay::start(
        &relay_path,
        serving.broker.socket_path(),
        AnswerDroppingRelay::call,
    );

    let error = match forward_call_with_status(
        &relay_path,
        "demo.hello",
        json!({"subject": "a"}),
        &fixture.worktree,
        None,
        "cli",
    ) {
        Err(ForwardCallError::CallerAudit(error)) => error,
        Err(ForwardCallError::BrokerAudit(error)) => panic!("the broker answered: {error}"),
        Ok(value) => panic!("the answer is lost: {value}"),
    };
    let OrbitError::OutcomeUnknown {
        mcp_call_id,
        message,
    } = &error
    else {
        panic!("an unknown outcome: {error:?}");
    };
    let key = mcp_call_id
        .strip_prefix("broker:demo.hello:key-")
        .unwrap_or_else(|| panic!("the id names the key: {mcp_call_id}"));
    assert!(
        message.contains("check its effect")
            && message.contains(&format!("orbit tool call-state --key {key}")),
        "{message}"
    );

    // A fresh client asks the host instead of calling again.
    let known = call_state(serving.broker.socket_path(), Some(key), &fixture.worktree)
        .expect("the run reads its call");
    assert_eq!(known["calls"][0]["state"], "completed", "{known}");
    assert_eq!(known["calls"][0]["status"], "success");
    assert_eq!(serving.rows("demo.hello").len(), 1, "the call ran once");
}

#[test]
fn a_caller_without_its_key_sees_every_call_of_its_run_that_may_be_its_own() {
    if crate::runtime::run_isolated_test(std::any::type_name_of_val(
        &a_caller_without_its_key_sees_every_call_of_its_run_that_may_be_its_own,
    )) {
        return;
    }
    let fixture = Fixture::new();
    fixture.mutating_plugin("demo", ECHO_BACKEND);
    let serving = serve(&fixture, fixture.run(&["demo.hello"]));
    // A caller that crashed before it printed its key: two calls alike, and
    // one that is not.
    for (key, subject) in [
        ("k-alike-first-000001", "a"),
        ("k-alike-second-00001", "a"),
        ("k-different-00000001", "b"),
    ] {
        let response = serving.call(keyed(&fixture, json!({"subject": subject}), key));
        assert_eq!(response["ok"], true, "{response}");
        std::thread::sleep(Duration::from_millis(5));
    }

    let listed = calls(&serving.call(state_read(&fixture.worktree, None)));
    let keys: Vec<_> = listed.iter().map(|call| call["key"].clone()).collect();
    assert_eq!(
        keys,
        vec![
            json!("k-different-00000001"),
            json!("k-alike-second-00001"),
            json!("k-alike-first-000001")
        ],
        "newest first"
    );
    assert_eq!(
        listed[1]["input_digest"], listed[2]["input_digest"],
        "both alike calls are listed, so neither is taken for the caller's"
    );
    assert_ne!(listed[0]["input_digest"], listed[1]["input_digest"]);
    for call in &listed {
        assert_eq!(call["tool"], "demo.hello");
        assert_eq!(call["state"], "completed");
        assert!(call["claimed_at"].is_string() && call["execution_id"].is_string());
    }
}

/// What the run is told of the call under [`KEY`], and the call's plugin
/// steps as `outcome: receipt`.
fn plugin_call_record(serving: &Serving, fixture: &Fixture) -> (Value, Vec<String>) {
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    let call = loop {
        let call = calls(&serving.call(state_read(&fixture.worktree, Some(KEY)))).pop();
        match call {
            Some(call) if call["state"] == "pending" && std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(50));
            }
            Some(call) => break call,
            None => return (Value::Null, Vec::new()),
        }
    };
    let steps = plugin_call_steps(
        serving,
        call["execution_id"].as_str().expect("execution id"),
    );
    (call, steps)
}

/// The `plugin_call` steps of the call under `execution_id`, as `outcome: receipt`.
fn plugin_call_steps(serving: &Serving, execution_id: &str) -> Vec<String> {
    serving
        .runtime
        .stored()
        .stores()
        .host_store()
        .read()
        .expect("read the host store")
        .audit_step()
        .list(execution_id)
        .expect("list the call's steps")
        .into_iter()
        .filter(|step| step.kind == "plugin_call")
        .map(|step| {
            assert_eq!(step.target.as_deref(), Some("demo.hello"));
            format!(
                "{}: {}",
                step.outcome.as_str(),
                step.receipt.unwrap_or_default()
            )
        })
        .collect()
}

/// Wait in-process until the host has recorded the call under [`KEY`] as
/// prepared: claimed, with its `prepared` plugin step in the store, before its
/// backend runs. Each poll asks the broker, so a broker that stops answering
/// fails the poll at once. A call that settles without that step can never
/// reach it, so it fails too. The wait is bounded by a deadline.
fn await_prepared_call(serving: &Serving, fixture: &Fixture) {
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(call) = calls(&serving.call(state_read(&fixture.worktree, Some(KEY)))).pop() {
            let execution_id = call["execution_id"].as_str().expect("execution id");
            if plugin_call_steps(serving, execution_id)
                .iter()
                .any(|step| step == "prepared: ")
            {
                return;
            }
            assert_eq!(
                call["state"], "pending",
                "settled before its prepared step: {call}"
            );
        }
        assert!(
            std::time::Instant::now() < deadline,
            "no prepared step was recorded for the call within 30s"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// A plugin's call is one step of its reserved call, recorded before the
/// backend gets it. The backend's answer settles it. A backend stopped or lost
/// before it answered leaves the call unsettled, never shown as complete, and
/// a read that may store a rotated secret is recorded like a change.
#[test]
fn a_plugin_call_whose_backend_never_answered_stays_unsettled() {
    if crate::runtime::run_isolated_test(std::any::type_name_of_val(
        &a_plugin_call_whose_backend_never_answered_stays_unsettled,
    )) {
        return;
    }
    if !orbit_exec::macos_sandbox_test_guard(
        &orbit_common::EnvSnapshot::capture(),
        "a_plugin_call_whose_backend_never_answered_stays_unsettled",
    ) {
        return;
    }
    const MUTATING: &str = "execution_kind: mutating\n      agent_callable: true";
    const READ: &str = "execution_kind: read_only";
    const ROTATES: Option<&str> = Some("    - name: refresh_token\n      rotatable: true\n");
    const LIMITED: &str = "exec\n    timeout_ms: 2000";
    let exits = "#!/bin/sh\ncat >/dev/null\nexit 3\n";
    let hangs = "#!/bin/sh\ncat >/dev/null\nexec sleep 60\n";
    // Stopped at its limit, it still ends with a code of its own.
    let ends_when_stopped = "#!/bin/sh\ncat >/dev/null\ntrap 'exit 0' TERM\nsleep 60 &\nwait\n";
    // backend, kind, tool, secrets, subject -> state, row status, steps
    let cases = [
        (
            "answers",
            ECHO_BACKEND,
            "exec",
            MUTATING,
            None,
            "x",
            "completed",
            "success",
            "committed: the backend exited with code 0",
        ),
        (
            "fails",
            exits,
            "exec",
            MUTATING,
            None,
            "x",
            "completed",
            "failure",
            "committed: the backend exited with code 3",
        ),
        (
            "times out",
            ends_when_stopped,
            LIMITED,
            MUTATING,
            None,
            "x",
            "unsettled",
            "failure",
            "prepared: ",
        ),
        (
            "answers over mcp",
            MCP_BACKEND,
            "mcp",
            MUTATING,
            None,
            "answer",
            "completed",
            "success",
            "committed: the backend answered",
        ),
        (
            "ends its mcp session",
            MCP_BACKEND,
            "mcp",
            MUTATING,
            None,
            "x",
            "unsettled",
            "failure",
            "prepared: ",
        ),
        (
            "reads and rotates",
            ROTATING_BACKEND,
            "exec",
            READ,
            ROTATES,
            "x",
            "completed",
            "success",
            "committed: the backend exited with code 0; stored secret refresh_token",
        ),
        (
            "rotates, then times out",
            ROTATE_THEN_HANG,
            LIMITED,
            READ,
            ROTATES,
            "x",
            "completed",
            "failure",
            "committed: no answer to a read; stored secret refresh_token",
        ),
    ];
    for (case, backend, kind, execution, secrets, subject, state, status, step) in cases {
        let fixture = Fixture::new();
        let grants: &[&str] = if execution == MUTATING {
            &["agent_tools"]
        } else {
            &[]
        };
        fixture.plugin_with("demo", backend, secrets, kind, execution, grants);
        if secrets.is_some() {
            set_plugin_secret(
                fixture.runtime().stored(),
                "demo",
                "refresh_token",
                &PluginSecretValue::new("first-token-2a9".to_string()).expect("secret value"),
            )
            .expect("set refresh token");
        }
        let serving = serve(&fixture, fixture.run(&["demo.hello"]));
        let answer = serving.call(keyed(&fixture, json!({"subject": subject}), KEY));
        assert_eq!(answer["ok"], status == "success", "{case}: {answer}");
        let (call, steps) = plugin_call_record(&serving, &fixture);
        assert_eq!(call["state"], state, "{case}: {call}");
        assert_eq!(call["status"], status, "{case}: {call}");
        assert_eq!(steps, [step], "{case}");
        if secrets.is_some() {
            let stored = PluginSecretStore::new(&fixture.global_root)
                .get("demo", "refresh_token")
                .expect("read")
                .expect("set");
            assert_eq!(stored.value.expose(), "rotated-token-7d1", "{case}");
        }
    }

    // The caller hangs up while its backend runs: the host stops the backend.
    let fixture = Fixture::new();
    fixture.plugin_with("demo", hangs, None, "exec", MUTATING, &["agent_tools"]);
    let serving = serve(&fixture, fixture.run(&["demo.hello"]));
    let body = keyed(&fixture, json!({"subject": "x"}), KEY).to_string();
    let mut stream = UnixStream::connect(serving.broker.socket_path()).expect("connect");
    stream
        .write_all(&u32::try_from(body.len()).expect("len").to_be_bytes())
        .expect("send length");
    stream.write_all(body.as_bytes()).expect("send body");
    await_prepared_call(&serving, &fixture);
    drop(stream);
    let (call, steps) = plugin_call_record(&serving, &fixture);
    assert_eq!(call["state"], "unsettled", "hung up: {call}");
    assert_eq!(steps, ["prepared: "], "hung up");
    drop(serving);
    drop(fixture);

    // A read that can store nothing claims no key and records no step.
    let fixture = Fixture::new();
    fixture.plugin("demo", ECHO_BACKEND, None);
    let serving = serve(&fixture, fixture.run(&["demo.hello"]));
    let answer = serving.call(keyed(&fixture, json!({"subject": "x"}), KEY));
    assert_eq!(answer["ok"], true, "{answer}");
    assert_eq!(
        plugin_call_record(&serving, &fixture),
        (Value::Null, Vec::new())
    );
}
