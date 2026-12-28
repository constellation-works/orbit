//! Public retirement and the deterministic follower route through real stdio.

use super::*;

const OPERATIONS: &[&str] = &[
    "orbit.drain.probe",
    "orbit.drain.receipt.lookup",
    "orbit.drain.claim.bind",
    "orbit.drain.claim.settle",
    "orbit.task.pull",
];

/// Owner-side drain read with no MCP scope and no follower route: the public
/// surface never registers it, so it is unknown there rather than policy-denied.
const UNADVERTISED_OWNER_READS: &[&str] = &["orbit.drain.claims"];

fn audit_rows(workspace: &McpWorkspace, name: &str) -> Vec<Value> {
    let output = orbit_ok(
        McpWorkspace::orbit_command(&workspace.work, &workspace.home)
            .args(["audit", "list", "--tool", name, "--json", "--limit", "100"]),
    );
    serde_json::from_slice::<Value>(&output.stdout)
        .unwrap()
        .as_array()
        .unwrap()
        .clone()
}

#[test]
fn public_drain_calls_and_spoofed_initialize_are_refused_and_audited() {
    let workspace = McpWorkspace::init();
    let mut clients = vec![
        workspace.serve(),
        workspace.serve_with_args(&["--operator"]),
        workspace.serve_with_args(&["--mode", "federated"]),
        workspace.serve_with_args_and_env(
            &[],
            &[
                ("ORBIT_MANAGED_RUN_CONTEXT", "1"),
                ("ORBIT_ACTIVITY_TOOLS", "orbit.*"),
                ("ORBIT_AGENT_NAME", "codex"),
            ],
        ),
    ];
    let child = McpWorkspace::orbit_command(&workspace.work, &workspace.home)
        .args(["mcp", "serve", "--remote-caller-machine-id", "hm_follower"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map(ChildGuard::new)
        .unwrap();
    let mut params = McpClient::initialize_params(
        "orbit-federated-mux",
        Some(workspace.work.to_str().unwrap()),
    );
    params["_meta"]["orbit"]["internal_drain"] = json!(true);
    params["_meta"]["orbit"]["effective_capabilities"] = json!(["agent", "operator"]);
    let (spoofed, response) = McpClient::initialized(child, params);
    assert!(response.get("error").is_none(), "{response}");
    clients.push(spoofed);
    let baseline = clients[0].call_tool_ok("orbit_task_list", json!({}));
    for (index, client) in clients.iter_mut().enumerate() {
        let response = client.request("tools/list", Value::Null);
        let names = response["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["name"].as_str().unwrap())
            .collect::<BTreeSet<_>>();
        assert_eq!(
            names.contains("orbit_task_recover"),
            index == 1,
            "the public owner recovery family (retry_handoff) is advertised only to the operator session"
        );
        for name in OPERATIONS {
            let advertised = orbit_types::tool::mcp_advertised_tool_name(name);
            assert!(!names.contains(name) && !names.contains(advertised.as_str()));
            for spelling in [*name, advertised.as_str()] {
                assert_eq!(
                    client.call_tool_err(spelling, json!({}))["code"],
                    "policy_denied"
                );
            }
            let refused = client.request(
                "orbit/internal/drain/call",
                json!({"protocol":1,"name":name,"arguments":{}}),
            );
            assert_eq!(refused["result"]["isError"], true, "{refused}");
            assert_eq!(
                refused["result"]["structuredContent"]["code"],
                "policy_denied"
            );
        }
        for name in UNADVERTISED_OWNER_READS {
            let advertised = orbit_types::tool::mcp_advertised_tool_name(name);
            assert!(!names.contains(name) && !names.contains(advertised.as_str()));
            // The refusal code depends on the client's selector gate (unknown
            // selector or unknown tool); `call_tool_err` asserts the call is refused.
            for spelling in [*name, advertised.as_str()] {
                client.call_tool_err(spelling, json!({}));
            }
            // Not an internal drain operation at all, so the protocol refuses the name.
            let refused = client.request(
                "orbit/internal/drain/call",
                json!({"protocol":1,"name":name,"arguments":{}}),
            );
            assert_eq!(refused["error"]["code"], -32602, "{refused}");
        }
        assert!(names.contains("orbit_task_add"));
        assert_eq!(names.contains("orbit_workflow"), index == 1);
        let preflight = client.request("orbit/internal/drain/preflight", json!({}));
        assert_eq!(preflight["error"]["code"], -32601);
    }
    assert_eq!(
        clients[0].call_tool_ok("orbit_task_list", json!({})),
        baseline
    );
    drop(clients);
    for name in OPERATIONS {
        let rows = audit_rows(&workspace, name);
        assert_eq!(
            rows.len(),
            15,
            "all public and custom refusals are durable: {rows:?}"
        );
        assert!(rows.iter().all(|row| row["status"] == "denied"), "{rows:?}");
    }
}

/// Run the fixture's Rust transport client in a clean child as well as its
/// server processes: SshDestinationProbe reads the client's PATH and identity.
/// Returns true inside that child, where the body runs.
fn isolated(test: &str) -> bool {
    // libtest names a test by its module path below the crate root.
    let qualified = format!(
        "{}::{test}",
        module_path!().split_once("::").expect("test module").1
    );
    !crate::isolated_test::run_in_child(&qualified)
}

#[cfg(unix)]
fn ssh_fixture(owner: &McpWorkspace, bin: &Path, log: &Path, lose_answer: &Path) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(bin).unwrap();
    // Execute exactly the runtime-composed remote argv, changing only the
    // destination machine's executable and filesystem roots. Drop one committed
    // admission answer to exercise OutcomeUnknown and a new owner process.
    let script = format!(
        r#"#!/usr/bin/env python3
import json, os, shlex, subprocess, sys, threading
argv = shlex.split(sys.argv[-1])
assert argv.pop(0) == 'orbit'
env = os.environ.copy()
env['HOME'] = {home}
env['USERPROFILE'] = {home}
child = subprocess.Popen([{binary}] + argv, cwd={work}, env=env,
    stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
def forward():
    for line in sys.stdin.buffer:
        with open({log}, 'ab') as evidence: evidence.write(line)
        child.stdin.write(line)
        child.stdin.flush()
    child.stdin.close()
threading.Thread(target=forward, daemon=True).start()
def exit_now():
    # forward() is blocked reading stdin under its buffer lock, so interpreter
    # finalization would abort on it [ORB-15926]. Exit without finalizing.
    sys.stdout.flush()
    os._exit(0)
for line in child.stdout:
    message = json.loads(line)
    receipt = message.get('result', {{}}).get('structuredContent', {{}}).get('receipt')
    if receipt and receipt.get('claim') and os.path.exists({lose}):
        os.rename({lose}, {lose} + '.consumed')
        child.terminate()
        child.wait()
        exit_now()
    sys.stdout.buffer.write(line)
    sys.stdout.buffer.flush()
child.wait()
exit_now()
"#,
        home = json!(owner.home),
        work = json!(owner.work),
        binary = json!(env!("CARGO_BIN_EXE_orbit")),
        log = json!(log),
        lose = json!(lose_answer)
    );
    std::fs::write(bin.join("ssh"), script).unwrap();
    std::fs::set_permissions(bin.join("ssh"), std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
#[cfg(unix)]
fn follower_internal_transport_reconciles_lost_admission_and_fences_claims() {
    if !isolated("follower_internal_transport_reconciles_lost_admission_and_fences_claims") {
        return;
    }
    use orbit_mcp::federated::{Destination, FederatedMcpHost, SshDestinationProbe};
    use orbit_types::tool::ToolSessionContext;
    use std::sync::Arc;

    let owner = McpWorkspace::init();
    // This transport fixture claims work without a before-landing review lane.
    owner.run_ok(&["config", "set", "review.timing", "off"]);
    let mut public = owner.serve_with_args(&["--operator"]);
    let discovery = public.call_tool_ok("orbit_workspace_list", json!({}));
    let machine = discovery["machine_id"].as_str().unwrap();
    let workspace_id = discovery["workspaces"][0]["id"].as_str().unwrap();
    let selector = format!("{machine}/{workspace_id}");
    std::fs::write(owner.work.join("work.rs"), "fn work() {}\n").unwrap();
    let task = public.call_tool_ok("orbit_task_add", json!({"title":"Internal protocol fixture",
        "description":"Disposable claim", "complexity":"low", "model":"codex", "context_files":["file:work.rs"]}));
    let id = task["id"].as_str().unwrap();
    public.call_tool_ok(
        "orbit_task_update",
        json!({"id":id,"plan":"Implement work.rs and validate"}),
    );
    public.call_tool_ok("orbit_task_update", json!({"id":id,"status":"backlog"}));

    let bin = owner._temp.path().join("follower-bin");
    let log = owner._temp.path().join("internal-wire.jsonl");
    let lose = owner._temp.path().join("lose-next-answer");
    ssh_fixture(&owner, &bin, &log, &lose);
    let path = stub_first_path(&bin);
    let _path = test_env::scoped([("PATH", Some(path.to_str().unwrap()))]);
    let host = |caller: &str| {
        FederatedMcpHost::new(
            vec![Destination::ssh("isolated-owner", machine)],
            Arc::new(SshDestinationProbe::new(
                &orbit_common::Env::capture(),
                caller.into(),
                Duration::from_secs(30),
                Duration::from_secs(30),
                None,
                orbit_mcp::McpSessionAuthority::Agent,
            )),
        )
    };
    let follower = host("hm_follower");
    let call = |peer: &FederatedMcpHost, name: &str, mut input: Value| {
        input["workspace"] = json!(selector);
        peer.call_internal_drain(name, input, ToolSessionContext::default())
    };
    let probe = call(&follower, "orbit.drain.probe", json!({})).unwrap();
    assert_eq!(probe["owner_machine_id"], machine);
    assert_eq!(probe["session"]["caller_machine_id"], "hm_follower");
    let request = json!({"request_id":"same-admission", "caller_version":probe["binary_version"],
        "caller_schema":probe["protocol_schema"],"caller_before_pr":false,
        "run_context":{"run_id":"follower-drain","job_name":"workspace_pull_pipeline","machine_name":"follower-host"},"ship":probe["ship"]});
    std::fs::write(&lose, "drop the next committed reply").unwrap();
    let lost = call(&follower, "orbit.task.pull", request.clone()).unwrap_err();
    assert!(
        matches!(lost, orbit_common::OrbitError::OutcomeUnknown { .. }),
        "{lost}"
    );
    let lookup = call(
        &follower,
        "orbit.drain.receipt.lookup",
        json!({"request_id":"same-admission"}),
    )
    .unwrap();
    assert_eq!(lookup["outcome"], "found", "{lookup}");
    let admitted = call(&follower, "orbit.task.pull", request.clone()).unwrap();
    assert_eq!(admitted["receipt"], lookup["receipt"]);
    assert_eq!(admitted["receipt"]["claim"]["task_id"], id);
    assert_eq!(
        admitted["receipt"]["claim"]["executed_on"]["machine_id"],
        "hm_follower"
    );
    assert_eq!(
        admitted["receipt"]["claim"]["executed_on"]["machine_name"],
        "follower-host"
    );
    assert_eq!(
        admitted["receipt"]["claim"]["run_context"]["machine_name"],
        "follower-host"
    );
    let claim = admitted["receipt"]["claim"]["claim_id"].clone();
    let bind = json!({"claim_id":claim,"run_id":"leaf-1","ship":probe["ship"]});
    assert!(call(&host("hm_wrong"), "orbit.drain.claim.bind", bind.clone()).is_err());
    let bound = call(&follower, "orbit.drain.claim.bind", bind.clone()).unwrap();
    assert_eq!(bound["phase"], "running");
    // A real SSH worker session is not authority for internal projections.
    // Only the runtime-selected host server mode accepts them; an agent's
    // initialize metadata cannot select it.
    let binding = orbit_types::tool::WorkerInvocation {
        owner_machine_id: machine.into(),
        owner_workspace_id: workspace_id.into(),
        owner_destination: selector.clone(),
        task_id: id.into(),
        claim_id: claim.as_str().unwrap().into(),
        execution: orbit_types::task::ExecutionLocation {
            machine_id: "hm_follower".into(),
            machine_name: None,
        },
        bound_run_id: "leaf-1".into(),
    };
    let worker_session = ToolSessionContext {
        worker_invocation: Some(binding.clone()),
        ..Default::default()
    };
    let update = json!({"id":id,"workspace":selector,"_worker_update":{
        "evidence":{"summary":"host summary","artifacts":[]},"external_refs":[],"status":"in-progress",
        "expected_status":"in-progress","status_note":"host note"
    }});
    for input in [
        update.clone(),
        json!({"id":id,"workspace":selector,"_worker_read":"tasks"}),
    ] {
        assert!(
            orbit_tools::OwnerCoordinator::call(
                &follower,
                "orbit.task.update",
                input,
                worker_session.clone()
            )
            .is_err()
        );
    }
    let child = McpWorkspace::orbit_command(&owner.work, &owner.home)
        .args(["mcp", "serve", "--remote-caller-machine-id", "hm_follower"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map(ChildGuard::new)
        .unwrap();
    let mut params =
        McpClient::initialize_params("orbit-federated-mux", Some(&owner.work.to_string_lossy()));
    params["_meta"]["orbit"]["worker_invocation"] = json!(binding);
    params["_meta"]["orbit"]["worker_host_call"] = json!(true);
    let (mut agent, response) = McpClient::initialized(child, params);
    assert!(response.get("error").is_none(), "{response}");
    let mut agent_update = update.clone();
    agent_update["workspace"] = json!(workspace_id);
    assert_eq!(
        agent.call_tool_err("orbit_task_update", agent_update)["code"],
        "policy_denied"
    );
    assert!(
        public.call_tool_ok("orbit_task_show", json!({"id":id}))["execution_summary"]
            .as_str()
            .unwrap()
            .is_empty()
    );
    let host_session = ToolSessionContext {
        worker_host_call: true,
        ..worker_session
    };
    let updated = orbit_tools::OwnerCoordinator::call(
        &follower,
        "orbit.task.update",
        update,
        host_session.clone(),
    )
    .unwrap();
    assert_eq!(updated["execution_summary"], "host summary");
    let task = orbit_tools::OwnerCoordinator::call(
        &follower,
        "orbit.task.show",
        json!({"id":id,"workspace":selector,"_worker_read":"task"}),
        host_session,
    )
    .unwrap();
    assert_eq!(task["id"], id);
    assert_eq!(task["execution_summary"], "host summary");
    assert_eq!(
        call(&follower, "orbit.drain.claim.bind", bind.clone()).unwrap(),
        bound
    );
    let mut wrong_run = bind.clone();
    wrong_run["run_id"] = json!("leaf-2");
    assert!(call(&follower, "orbit.drain.claim.bind", wrong_run).is_err());
    let mut stale = bind;
    stale["claim_id"] = json!("stale-claim");
    assert!(
        call(&follower, "orbit.drain.claim.bind", stale)
            .unwrap_err()
            .to_string()
            .contains("stale_claim")
    );
    let mut mismatch = request;
    mismatch["run_context"]["run_id"] = json!("another-drain");
    assert!(
        call(&follower, "orbit.task.pull", mismatch)
            .unwrap_err()
            .to_string()
            .contains("request_mismatch")
    );
    // [ORB-20906] The settlement carries the leaf's own run record: its job,
    // build and failing step.
    let leaf_run = json!({
        "run_id": "leaf-1",
        "job_id": "task_claimed_pr_pipeline",
        "build": {"version": "9.9.9", "source_commit": "abc1234", "dirty": false},
        "root_cause": {"step": "implement_one", "code": "agent_failed", "message": "Fixture failed"},
    });
    let failure = json!({"claim_id":claim,"run_id":"leaf-1","settlement":{"Fail":{"summary":"Fixture failed","comment":null,"artifacts":[],"leaf_run":leaf_run}}});
    assert!(
        call(
            &host("hm_wrong"),
            "orbit.drain.claim.settle",
            failure.clone()
        )
        .is_err()
    );
    let mut wrong_run = failure.clone();
    wrong_run["run_id"] = json!("leaf-2");
    // The refusal's kind crosses the wire, so a follower need not read its text.
    let refused = call(&follower, "orbit.drain.claim.settle", wrong_run).unwrap_err();
    assert!(
        matches!(&refused, orbit_common::OrbitError::RemoteTool { payload, .. }
            if payload["claim_refusal"] == "stale_claim"),
        "{refused:?}"
    );
    let settled = call(&follower, "orbit.drain.claim.settle", failure.clone()).unwrap();
    assert_eq!(settled["phase"], "failed");
    // A replay naming other evidence is refused, and the first record stands.
    let mut replay = failure.clone();
    replay["settlement"]["Fail"]["leaf_run"]["job_id"] = json!("task_claimed_local_pipeline");
    // The follower matches the owner's refusal in the payload; the route's
    // display message also names the owner's machine.
    let mismatched = call(&follower, "orbit.drain.claim.settle", replay).unwrap_err();
    assert!(
        matches!(&mismatched, orbit_common::OrbitError::RemoteTool {
            code: orbit_common::RemoteToolCode::InvalidInput,
            message,
            payload,
        } if payload["message"] == "invalid input: mutation_mismatch"
            && message.ends_with(": invalid input: mutation_mismatch")),
        "{mismatched:?}"
    );
    assert_eq!(
        call(&follower, "orbit.drain.claim.settle", failure).unwrap(),
        settled
    );
    let reopened = call(
        &follower,
        "orbit.drain.receipt.lookup",
        json!({"request_id":"same-admission"}),
    )
    .unwrap();
    assert_eq!(reopened["receipt"], admitted["receipt"]);
    assert_eq!(reopened["current_claim"]["phase"], "failed");
    assert_eq!(
        public.call_tool_ok("orbit_task_show", json!({"id":id}))["status"],
        "blocked"
    );
    let claims = orbit_ok(
        McpWorkspace::orbit_command(&owner.work, &owner.home)
            .env("ORBIT_OPERATOR", "1")
            .args(["tool", "run", "orbit.drain.claims", "--input", "{}"]),
    );
    let claims: Value = serde_json::from_slice(&claims.stdout).unwrap();
    assert_eq!(
        claims.as_array().unwrap().len(),
        1,
        "one durable admission/effect: {claims}"
    );
    // [ORB-14439] The follower's leaf never enters the owner's run history;
    // a read-only failure scan on the owner, which holds no operator grant,
    // still reads the leaf's failure settlement.
    let settlements = orbit_ok(McpWorkspace::orbit_command(&owner.work, &owner.home).args([
        "run",
        "settlements",
        "--no-reconcile",
        "--json",
    ]));
    let settlements: Value = serde_json::from_slice(&settlements.stdout).unwrap();
    let settlement = &settlements["settlements"][0];
    assert_eq!(settlement["task_id"], id, "{settlements}");
    assert_eq!(settlement["machine_id"], "hm_follower", "{settlements}");
    assert_eq!(settlement["leaf_run_id"], "leaf-1", "{settlements}");
    assert_eq!(settlement["kind"], "fail", "{settlements}");
    assert_eq!(settlement["reason"], "Fixture failed", "{settlements}");
    let settled_at = settlement["settled_at"]
        .as_str()
        .expect("settlement timestamp");
    let table = orbit_ok(McpWorkspace::orbit_command(&owner.work, &owner.home).args([
        "run",
        "settlements",
        "--no-reconcile",
        "--format",
        "table",
    ]));
    let table = String::from_utf8(table.stdout).unwrap();
    assert!(
        table.contains("SETTLED_AT")
            && table.contains("REASON")
            && table.contains("Fixture failed"),
        "{table}"
    );
    assert!(
        table.contains(settled_at.get(11..16).expect("UTC hour and minute")),
        "short timestamp missing from table: {table}"
    );
    assert!(
        !table.contains(settled_at),
        "raw timestamp in table: {table}"
    );
    let evidence = &settlement["run_evidence"];
    assert_eq!(evidence["provenance"], "settlement", "{settlements}");
    assert_eq!(
        evidence["job_id"], "task_claimed_pr_pipeline",
        "{settlements}"
    );
    assert_eq!(
        evidence["build"]["source_commit"], "abc1234",
        "{settlements}"
    );
    assert_eq!(evidence["build_state"], "recorded", "{settlements}");
    assert_eq!(
        evidence["root_cause"]["step"], "implement_one",
        "{settlements}"
    );
    assert_eq!(evidence["root_cause_state"], "recorded", "{settlements}");
    // The scan reads the owner's own store; reading a follower's run record
    // is an operator's, never an agent's or a managed scan's.
    let refused = McpWorkspace::orbit_command(&owner.work, &owner.home)
        .env("ORBIT_TASK_ACTOR_KIND", "agent")
        .args([
            "run",
            "settlements-hydrate",
            "--follower-workspace",
            "x",
            "--json",
        ])
        .output()
        .expect("run fixture orbit CLI");
    assert!(!refused.status.success(), "{refused:?}");
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("requires the operator"),
        "{refused:?}"
    );
    let wrong_workspace = follower
        .call_internal_drain(
            "orbit.drain.probe",
            json!({"workspace":format!("{machine}/ws_missing")}),
            ToolSessionContext::default(),
        )
        .unwrap_err();
    assert!(matches!(
        wrong_workspace,
        orbit_common::OrbitError::StaleRoute(_)
    ));
    for name in OPERATIONS {
        let rows = audit_rows(&owner, name);
        assert!(
            rows.iter().any(|row| row["status"] == "success"),
            "{name}: {rows:?}"
        );
        assert!(
            rows.iter()
                .any(|row| row["caller_machine_id"] == "hm_follower"),
            "caller attribution: {rows:?}"
        );
    }
    for name in ["orbit.drain.claim.bind", "orbit.drain.claim.settle"] {
        let rows = audit_rows(&owner, name);
        assert!(
            rows.iter()
                .any(|row| row["status"] == "failure" && row["caller_machine_id"] == "hm_wrong"),
            "foreign refusal attribution: {rows:?}"
        );
        assert!(
            rows.iter().all(|row| row["process_machine_id"] == machine
                && row["transport"] == "ssh-mcp"
                && row["trace_id"].is_string()
                && row["origin_session_id"].is_string()),
            "trusted transport audit: {rows:?}"
        );
    }
    let requests = std::fs::read_to_string(log)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    let admissions = requests
        .iter()
        .filter(|r| {
            r["method"] == "orbit/internal/drain/call" && r["params"]["name"] == "orbit.task.pull"
        })
        .collect::<Vec<_>>();
    assert_eq!(
        admissions[0]["params"]["arguments"]["request_id"],
        admissions[1]["params"]["arguments"]["request_id"]
    );
    let mut worker_route = false;
    for request in requests {
        if request["method"] == "initialize" {
            worker_route = !request["params"]["_meta"]["orbit"]["worker_invocation"].is_null();
        }
        if request["method"] == "tools/list" {
            assert!(
                worker_route,
                "internal drain preflight must not use public discovery"
            );
        }
    }

    // Bind this isolated test process as the agent provider. Its descendants
    // retain the immutable binding even when their activity env is removed,
    // so the agent cannot launch the host channel itself.
    use orbit_core::test_support::fixture_engine::RunLifecycle;

    let runtime = orbit_core::runtime::with_worker_invocation(
        orbit_core::composition::from_roots(&owner.home.join(".orbit"), &owner.work.join(".orbit"))
            .unwrap(),
        orbit_types::tool::WorkerInvocation {
            execution: orbit_types::task::ExecutionLocation {
                machine_id: machine.into(),
                machine_name: None,
            },
            ..binding
        },
        Arc::new(follower),
    )
    .unwrap();
    RunLifecycle::register_worker_process(
        &orbit_core::test_support::EngineHost::new(&runtime),
        std::process::id(),
    )
    .unwrap();
    let denied = McpWorkspace::orbit_command(&owner.work, &owner.home)
        .args([
            "mcp",
            "serve",
            "--remote-caller-machine-id",
            "hm_follower",
            "--worker-host",
        ])
        .output()
        .unwrap();
    assert!(
        !denied.status.success(),
        "a managed agent must not launch the host channel"
    );
    assert!(
        String::from_utf8_lossy(&denied.stderr)
            .contains("managed workers require an agent session"),
        "{}",
        String::from_utf8_lossy(&denied.stderr)
    );
}
