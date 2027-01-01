//! Workspace routing for `orbit task retry-handoff` across native CLI,
//! `orbit tool run`, federated MCP, and HTTP dashboard boundaries.

use orbit_core::test_support::fixture_store::contract::ExecutionClaimPhase;
use orbit_types::workflow::automation::SourceRevision;
use orbit_types::workflow::handoff::{
    AcceptedHandoff, HandoffAuthorization, HandoffAuthorizationSource, HandoffCandidate,
    HandoffDelivery, HandoffReview, LandingAttempt, LandingAttemptState, LandingRetryReceipt,
    LandingStartRequest, LandingStartState, TaskHandoff,
};
use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use super::{
    Dashboard, FEDERATED_OPERATOR, OPERATOR, OPERATOR_AGENT, Routed, Run, StdioClient, Value,
    add_task, argv, coordination_row_count, history_len, json, seed_live_claim, task,
};

const CLAIM: &str = "claim-retry-1";

const HANDOFF: &str = "retry-handoff-1";

const AUTHORIZATION: &str = "fixture-retry-approval";

const REASON: &str = "provider gate cleared";

const REQUEST_KEY: &str = "retry-1";

#[derive(Debug, Clone)]
struct SeededHandoff {
    candidate: String,
    base: String,
}

#[derive(Debug, PartialEq, Eq)]
struct RetryState {
    attempt: u32,
    state: LandingAttemptState,
    job_run_id: Option<String>,
    history: usize,
    rows: i64,
}

impl RetryState {
    fn read(runtime: &Run, task_id: &str) -> Self {
        let attempt = latest_attempt(runtime);
        Self {
            attempt: attempt.attempt,
            state: attempt.state,
            job_run_id: attempt.job_run_id,
            history: history_len(runtime, task_id),
            rows: coordination_row_count(runtime),
        }
    }
}

fn git_ok(repo: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(repo)
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.com",
        ])
        .args(args)
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .expect("git UTF-8")
        .trim()
        .to_string()
}

fn seed_stopped_handoff(runtime: &Run, task_id: &str) -> SeededHandoff {
    let repo = &runtime.base().paths().repo_root;
    let has_head = Command::new("git")
        .current_dir(repo)
        .args(["rev-parse", "--verify", "HEAD"])
        .output()
        .expect("check HEAD")
        .status
        .success();
    if !has_head {
        fs::write(repo.join("README.md"), "fixture\n").expect("write initial file");
        git_ok(repo, &["add", "README.md"]);
        git_ok(repo, &["commit", "-q", "-m", "initial fixture commit"]);
    }
    let base_branch = git_ok(repo, &["rev-parse", "--abbrev-ref", "HEAD"]);
    let base_commit = git_ok(repo, &["rev-parse", "HEAD"]);
    let base_tree = git_ok(repo, &["rev-parse", "HEAD^{tree}"]);

    git_ok(repo, &["checkout", "-q", "-b", "fixture-candidate"]);
    fs::create_dir_all(repo.join("src")).expect("create src dir");
    fs::write(repo.join("src/main.rs"), "fn main() {}\n").expect("write fixture file");
    git_ok(repo, &["add", "src/main.rs"]);
    git_ok(repo, &["commit", "-q", "-m", "fixture candidate"]);
    let candidate_commit = git_ok(repo, &["rev-parse", "HEAD"]);
    let candidate_tree = git_ok(repo, &["rev-parse", "HEAD^{tree}"]);
    git_ok(repo, &["checkout", "-q", &base_branch]);

    seed_live_claim(runtime, task_id, CLAIM, ExecutionClaimPhase::HandedOff);
    let workspace = runtime.base().workspace_id().expect("workspace ID");
    let claim = task::resolve_execution_claims(runtime.stored())
        .expect("resolve fixture claim")
        .into_iter()
        .find(|entry| entry.claim.claim_id == CLAIM)
        .expect("fixture claim")
        .claim;
    let now = chrono::Utc::now();
    let candidate = HandoffCandidate {
        repository: workspace.clone(),
        source_branch: "fixture-candidate".into(),
        base_branch: base_branch.clone(),
        landing_branch: base_branch.clone(),
        candidate: SourceRevision {
            commit: candidate_commit.clone(),
            tree: candidate_tree,
        },
        base: SourceRevision {
            commit: base_commit.clone(),
            tree: base_tree,
        },
        delivery: HandoffDelivery::LocalCandidate,
    };
    let accepted = AcceptedHandoff {
        handoff_id: HANDOFF.into(),
        handoff: TaskHandoff {
            schema_version: 1,
            workspace_id: workspace.clone(),
            task_id: task_id.into(),
            claim_id: CLAIM.into(),
            machine_id: claim.executed_on.machine_id.clone(),
            run_id: claim.run_context.run_id.clone(),
            candidate: candidate.clone(),
            review: HandoffReview::not_required(),
            execution_summary: "Fixture delivery".into(),
            validation: vec![],
            footprint_widening: vec![],
            owed_criteria: vec![],
            unmet_criteria: None,
            regression_from: vec![],
            visual: None,
        },
        required_commands: vec![],
        accepted_at: now,
    };
    let approval = HandoffAuthorization {
        authorization_id: AUTHORIZATION.into(),
        handoff_id: HANDOFF.into(),
        workspace_id: workspace.clone(),
        task_id: task_id.into(),
        claim_id: CLAIM.into(),
        candidate,
        approver: "fixture".into(),
        created_at: now,
        source: HandoffAuthorizationSource::Operator,
    };
    let start = LandingStartRequest {
        handoff_id: HANDOFF.into(),
        authorization_id: AUTHORIZATION.into(),
        state: LandingStartState::Pending,
        created_at: now,
    };
    let attempt = LandingAttempt {
        handoff_id: HANDOFF.into(),
        authorization_id: AUTHORIZATION.into(),
        task_id: task_id.into(),
        claim_id: CLAIM.into(),
        attempt: 1,
        state: LandingAttemptState::Stopped,
        job_run_id: Some("prior-landing-1".into()),
        evidence: Some("provider gate paused".into()),
        held_attempts: 0,
        created_at: now,
        updated_at: now,
    };
    let receipt = json!({
        "state": "full",
        "receipt": {
            "schema_version": 1,
            "request": {
                "request_id": claim.request_id,
                "caller_version": "fixture",
                "caller_schema": 1,
                "run_context": claim.run_context,
                "ship": {
                    "mode": "local",
                    "base_branch": base_branch,
                    "landing_branch": base_branch,
                    "completion": "review",
                    "authorization_reference": null,
                }
            },
            "machine_id": claim.executed_on.machine_id,
            "claim": claim,
            "task": null,
            "invalid_candidates": [],
            "deferred_conflicts": [],
            "queue_depth": 0,
        }
    });
    let receipt_key = orbit_common::security::release::sha256_hex(
        serde_json::to_string(&(&claim.executed_on.machine_id, &claim.request_id))
            .expect("serialize admission key")
            .as_bytes(),
    );

    let store = runtime.stored().sqlite_store().expect("SQLite store");
    let connection = store.connection();
    let connection = connection.lock().expect("SQLite connection");
    for (kind, id, payload) in [
        (
            "distributed-admission-receipt-v1",
            receipt_key.as_str(),
            receipt,
        ),
        ("distributed-handoff-v1", CLAIM, json!(accepted)),
        (
            "distributed-handoff-authorization-v1",
            HANDOFF,
            json!(approval),
        ),
        ("distributed-landing-start-v1", HANDOFF, json!(start)),
        ("distributed-landing-attempt-v1", HANDOFF, json!(attempt)),
    ] {
        connection
            .execute(
                "INSERT INTO task_coordination_rows \
                 (workspace_id, kind, row_id, payload_json, journal_id, created_at) \
                 VALUES (?1, ?2, ?3, ?4, 'fixture', ?5)",
                (&workspace, kind, id, payload.to_string(), now.to_rfc3339()),
            )
            .expect("seed stopped handoff row");
    }

    SeededHandoff {
        candidate: candidate_commit,
        base: base_commit,
    }
}

fn latest_attempt(runtime: &Run) -> LandingAttempt {
    let store = runtime.stored().sqlite_store().expect("SQLite store");
    let connection = store.connection();
    let connection = connection.lock().expect("SQLite connection");
    let raw: String = connection
        .query_row(
            "SELECT payload_json FROM task_coordination_rows \
             WHERE kind = 'distributed-landing-attempt-v1' AND row_id = ?1",
            [HANDOFF],
            |row| row.get(0),
        )
        .expect("landing attempt row");
    serde_json::from_str(&raw).expect("landing attempt")
}

fn assert_retry_receipt(runtime: &Run, actor: &str, request_key: &str, expected_attempt: u32) {
    let receipt: LandingRetryReceipt = runtime
        .stored()
        .stores()
        .tasks()
        .landing_retry_receipt(HANDOFF, request_key)
        .expect("read retry receipt")
        .expect("retry receipt row");
    assert_eq!(receipt.actor, actor);
    assert_eq!(receipt.attempt, expected_attempt);
    assert_eq!(receipt.request.reason, REASON);
    assert_eq!(receipt.request.request_key, request_key);
}

fn wait_for_landing_worker(runtime: &Run, run_id: &str) {
    let deadline = Instant::now() + Duration::from_secs(30);
    let jobs = runtime.stored().stores().jobs();
    let mut worker_pid = None;
    loop {
        if let Ok(Some(run)) = jobs.get_job_run(run_id) {
            if let Some(pid) = run.pid {
                worker_pid = Some(pid);
            }
            if run.state.is_terminal() {
                break;
            }
        }
        if Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    #[cfg(unix)]
    if let Some(pid) = worker_pid {
        let pid = pid as libc::pid_t;
        let exit_deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < exit_deadline {
            // SAFETY: kill with signal 0 only checks whether the process still exists.
            let alive = unsafe { libc::kill(pid, 0) } == 0;
            if !alive {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

fn native_args(
    global_workspace: Option<&str>,
    selection: &str,
    candidate: &str,
    base: &str,
    attempt: u32,
    request_key: &str,
) -> Vec<String> {
    let mut args = Vec::new();
    if let Some(workspace) = global_workspace {
        args.push("--workspace".into());
        args.push(workspace.into());
    }
    args.extend(argv(&format!(
        "task retry-handoff {HANDOFF} {selection} --candidate {candidate} --base {base} \
         --attempt {attempt} --state stopped --request {request_key} --json --reason"
    )));
    args.push(REASON.to_owned());
    args
}

fn tool_input(
    selector: &str,
    candidate: &str,
    base: &str,
    attempt: u32,
    request_key: &str,
) -> Value {
    json!({
        "workspace": selector,
        "handoff_id": HANDOFF,
        "expected_candidate_commit": candidate,
        "expected_base_commit": base,
        "expected_latest_attempt": attempt,
        "expected_latest_state": "stopped",
        "reason": REASON,
        "request_key": request_key,
    })
}

fn assert_retry_reply(
    reply: &Value,
    expected_task_id: &str,
    expected_submitted: bool,
    expected_host: Option<(&str, &str)>,
) -> String {
    assert_eq!(reply["handoff_id"], HANDOFF, "{reply}");
    assert_eq!(reply["task_id"], expected_task_id, "{reply}");
    assert_eq!(reply["attempt"], 2, "{reply}");
    assert_eq!(reply["submitted"], expected_submitted, "{reply}");
    assert_eq!(reply["redactions_applied"], false, "{reply}");
    assert_eq!(reply["redactions"], json!([]), "{reply}");
    match expected_host {
        Some((name, machine_id)) => {
            assert_eq!(reply["host"]["name"], name, "{reply}");
            assert_eq!(reply["host"]["machine_id"], machine_id, "{reply}");
        }
        None => {
            assert!(reply.get("host").is_none(), "{reply}");
        }
    }
    reply["run_id"]
        .as_str()
        .filter(|id| !id.is_empty())
        .unwrap_or_else(|| panic!("expected non-empty run_id: {reply}"))
        .to_string()
}

#[test]
fn routed_handoff_retry_reaches_selected_owner_with_parity_and_refusals() {
    if crate::isolated_test::run_in_child(
        "host_routing::handoff_retry::routed_handoff_retry_reaches_selected_owner_with_parity_and_refusals",
    ) {
        return;
    }

    for route in [
        "host flag",
        "host flag with matching workspace",
        "qualified owner selector",
        "qualified workspace with matching owner",
        "tool CLI",
        "federated MCP",
    ] {
        let routed = Routed::new();
        let selector = routed.bravo_selector();
        let local = &routed.local_runtime;
        let owner = &routed.remote_runtime;
        let local_id = &routed.local_task;
        let owner_id = &routed.remote_task;
        let owner_seeded = seed_stopped_handoff(owner, owner_id);
        // The same handoff ID is also retryable locally, so a fall-through
        // to the caller's checkout would be a real mutation.
        let local_seeded = seed_stopped_handoff(local, local_id);
        let before = RetryState::read(owner, owner_id);
        let local_before = RetryState::read(local, local_id);

        let invoke = |candidate: &str, attempt: u32, request_key: &str, expect_err: bool| {
            if route == "federated MCP" {
                let mut mcp = StdioClient::spawn(&routed.fleet, FEDERATED_OPERATOR);
                let mut input = tool_input(
                    &selector,
                    candidate,
                    &owner_seeded.base,
                    attempt,
                    request_key,
                );
                input["action"] = json!("retry_handoff");
                return if expect_err {
                    mcp.call_err("orbit_task_recover", input)
                } else {
                    mcp.call_ok("orbit_task_recover", input)
                };
            }
            let args = match route {
                "host flag" => native_args(
                    None,
                    "--host bravo --owner-workspace bravo-ws",
                    candidate,
                    &owner_seeded.base,
                    attempt,
                    request_key,
                ),
                "host flag with matching workspace" => native_args(
                    Some("bravo-ws"),
                    "--host bravo --owner-workspace bravo-ws",
                    candidate,
                    &owner_seeded.base,
                    attempt,
                    request_key,
                ),
                "qualified owner selector" => native_args(
                    None,
                    &format!("--owner-workspace {selector}"),
                    candidate,
                    &owner_seeded.base,
                    attempt,
                    request_key,
                ),
                "qualified workspace with matching owner" => native_args(
                    Some(&selector),
                    "--owner-workspace bravo-ws",
                    candidate,
                    &owner_seeded.base,
                    attempt,
                    request_key,
                ),
                "tool CLI" => {
                    let mut args = argv("tool run orbit.task.retry_handoff --json --input");
                    args.push(
                        tool_input(
                            &selector,
                            candidate,
                            &owner_seeded.base,
                            attempt,
                            request_key,
                        )
                        .to_string(),
                    );
                    args
                }
                _ => unreachable!(),
            };
            if expect_err {
                let (code, message) = routed.refused_with(&args, OPERATOR);
                json!({"code": code, "message": message})
            } else {
                routed.json_with(&args, OPERATOR)
            }
        };

        // Stale candidate commit and stale attempt number are refused before mutation.
        for (label, candidate, attempt, req_key, expected_needle) in [
            (
                "stale candidate",
                owner_seeded.base.as_str(),
                1,
                "stale-cand",
                "handoff candidate mismatch",
            ),
            (
                "stale attempt",
                owner_seeded.candidate.as_str(),
                2,
                "stale-att",
                "stale_claim",
            ),
        ] {
            let stale = invoke(candidate, attempt, req_key, true);
            assert_eq!(stale["code"], "invalid_input", "{route} {label}: {stale}");
            let message = stale["message"].as_str().unwrap_or_default();
            assert!(
                message.contains(expected_needle),
                "{route} {label}: expected {expected_needle:?} in {stale}"
            );
            assert_eq!(RetryState::read(owner, owner_id), before, "{route} {label}");
        }

        if route == "host flag" {
            assert_selection_and_authority_refusals(&routed, &selector, &owner_seeded);
            assert_eq!(RetryState::read(owner, owner_id), before);
        }

        let expected_host = match route {
            "tool CLI" | "federated MCP" => None,
            _ => Some(("bravo", routed.bravo.machine_id.as_str())),
        };
        let first = invoke(&owner_seeded.candidate, 1, REQUEST_KEY, false);
        let run_id = assert_retry_reply(&first, owner_id, true, expected_host);
        wait_for_landing_worker(owner, &run_id);

        let after_attempt = latest_attempt(owner);
        assert_eq!(after_attempt.attempt, 2, "{route}");
        assert_eq!(
            after_attempt.job_run_id.as_deref(),
            Some(run_id.as_str()),
            "{route}"
        );
        assert_retry_receipt(owner, &routed.fleet.local.machine_id, REQUEST_KEY, 2);

        // Idempotent replay returns the same run with submitted=false and adds no new attempt.
        let replay = invoke(&owner_seeded.candidate, 1, REQUEST_KEY, false);
        let replay_run_id = assert_retry_reply(&replay, owner_id, false, expected_host);
        assert_eq!(replay_run_id, run_id, "{route}: replay run_id");
        assert_eq!(latest_attempt(owner).attempt, 2, "{route}: replay attempt");

        // Local handoff on host A was never mutated.
        assert_eq!(RetryState::read(local, local_id), local_before, "{route}");

        if route == "host flag" {
            check_dashboard(&routed, &local_seeded, &local_before);
            check_offline_checkout_path_refusal(&routed, &selector, &owner_seeded);
        }
    }

    // Local parity: `--host local-box`, local-qualified `--owner-workspace`,
    // and local-qualified `--workspace` with matching `--owner-workspace` all
    // run locally without dialing any remote host.
    check_local_parity();

    // Alias matching and retired-name forwarding warnings across every routed form.
    check_alias_and_forward_warnings();
}

fn assert_selection_and_authority_refusals(
    routed: &Routed,
    selector: &str,
    seeded: &SeededHandoff,
) {
    let local_ws_id = routed
        .local_runtime
        .base()
        .workspace_id()
        .expect("local workspace id");
    let local_qualified = format!("{}/{local_ws_id}", routed.fleet.local.machine_id);
    let local_checkout = routed.fleet.local_repo.to_string_lossy().into_owned();
    let missing_bravo_ws = format!("{}/ws_missing000001", routed.bravo.machine_id);

    // Pre-mutation refusals that must not dial any remote host.
    for (global_ws, selection, expected_code, must_not_dial) in [
        (
            None,
            "--host nowhere --owner-workspace bravo-ws".to_string(),
            "unknown_host",
            true,
        ),
        (
            None,
            "--owner-workspace hm_unknown000001/ws_unknown000001".to_string(),
            "unknown_selector",
            true,
        ),
        (
            Some("hm_unknown000001/ws_unknown000001"),
            "--owner-workspace bravo-ws".to_string(),
            "unknown_selector",
            true,
        ),
        (
            Some("local-ws"),
            format!("--owner-workspace {selector}"),
            "capability_denied",
            false,
        ),
        (
            Some("ws_missing000001"),
            format!("--owner-workspace {selector}"),
            "capability_denied",
            false,
        ),
        (
            Some(local_checkout.as_str()),
            format!("--owner-workspace {selector}"),
            "capability_denied",
            true,
        ),
        (
            Some(selector),
            format!("--owner-workspace {local_checkout}"),
            "capability_denied",
            true,
        ),
        (
            Some(local_qualified.as_str()),
            format!("--owner-workspace {selector}"),
            "capability_denied",
            true,
        ),
        (
            Some(selector),
            "--host local-box --owner-workspace local-ws".to_string(),
            "capability_denied",
            true,
        ),
        (
            None,
            "--host bravo --owner-workspace no-such-ws".to_string(),
            "stale_route",
            false,
        ),
        (
            None,
            format!("--owner-workspace {missing_bravo_ws}"),
            "stale_route",
            false,
        ),
        (
            Some("local-ws"),
            "--host bravo --owner-workspace bravo-ws".to_string(),
            "capability_denied",
            false,
        ),
        (
            Some(local_qualified.as_str()),
            "--host bravo --owner-workspace bravo-ws".to_string(),
            "capability_denied",
            false,
        ),
        (
            Some(selector),
            "--owner-workspace local-ws".to_string(),
            "capability_denied",
            false,
        ),
    ] {
        routed.take_remote_argv();
        let args = native_args(
            global_ws,
            &selection,
            &seeded.candidate,
            &seeded.base,
            1,
            "bad-route",
        );
        let (code, message) = routed.refused_with(&args, OPERATOR);
        assert_eq!(code, expected_code, "{global_ws:?} {selection}: {message}");
        if must_not_dial {
            routed.assert_nothing_dialed(&format!("{global_ws:?} {selection} must not dial"));
        }
    }

    // Missing required `--owner-workspace` with `--host` and `--workspace` stays usage_error.
    routed.take_remote_argv();
    let missing_owner = argv(&format!(
        "--workspace bravo-ws task retry-handoff {HANDOFF} --host bravo \
         --candidate {} --base {} --attempt 1 --state stopped --request missing-owner \
         --json --reason gate",
        seeded.candidate, seeded.base
    ));
    let (code, message) = routed.refused_with(&missing_owner, OPERATOR);
    assert_eq!(code, "usage_error", "{message}");
    routed.assert_nothing_dialed("missing --owner-workspace must fail at parse time");

    // Non-operator callers are refused on the owner and never dial with `--operator`.
    for (selection, env) in [
        (
            "--host bravo --owner-workspace bravo-ws".to_string(),
            &[][..],
        ),
        (format!("--owner-workspace {selector}"), OPERATOR_AGENT),
    ] {
        routed.take_remote_argv();
        let args = native_args(
            None,
            &selection,
            &seeded.candidate,
            &seeded.base,
            1,
            "nonop-1",
        );
        let (code, message) = routed.refused_with(&args, env);
        assert!(
            matches!(code.as_str(), "capability_denied" | "capability_refused"),
            "{selection}: {code}: {message}"
        );
        let dialed = routed.take_remote_argv();
        assert!(
            !dialed.is_empty() && dialed.iter().all(|line| !line.contains("--operator")),
            "non-operator must never dial with --operator: {dialed:?}"
        );
    }
}

fn check_offline_checkout_path_refusal(routed: &Routed, selector: &str, seeded: &SeededHandoff) {
    let local_checkout = routed.fleet.local_repo.to_string_lossy().into_owned();
    let owner_before = RetryState::read(&routed.remote_runtime, &routed.remote_task);
    routed.fleet.unroute("bravo");
    routed.take_remote_argv();
    let args = native_args(
        Some(&local_checkout),
        &format!("--owner-workspace {selector}"),
        &seeded.candidate,
        &seeded.base,
        1,
        "offline-path",
    );
    let (code, message) = routed.refused_with(&args, OPERATOR);
    assert_eq!(code, "capability_denied", "{message}");
    routed.assert_nothing_dialed("local checkout path with unreachable remote owner must not dial");
    assert_eq!(
        RetryState::read(&routed.remote_runtime, &routed.remote_task),
        owner_before
    );
}

fn check_local_parity() {
    let routed = Routed::new();
    let local = &routed.local_runtime;
    let local_id = routed.local_task.clone();
    let seeded = seed_stopped_handoff(local, &local_id);
    let local_ws_id = local.base().workspace_id().expect("local workspace id");
    let local_qualified = format!("{}/{local_ws_id}", routed.fleet.local.machine_id);

    routed.take_remote_argv();
    let first = routed.json_with(
        &native_args(
            None,
            "--host local-box --owner-workspace local-ws",
            &seeded.candidate,
            &seeded.base,
            1,
            "local-k1",
        ),
        OPERATOR,
    );
    let run_id = assert_retry_reply(&first, &local_id, true, None);
    wait_for_landing_worker(local, &run_id);

    // Local host-qualified `--owner-workspace` replays the same local receipt without dialing.
    let by_qualified_owner = routed.json_with(
        &native_args(
            None,
            &format!("--owner-workspace {local_qualified}"),
            &seeded.candidate,
            &seeded.base,
            1,
            "local-k1",
        ),
        OPERATOR,
    );
    assert_eq!(
        assert_retry_reply(&by_qualified_owner, &local_id, false, None),
        run_id
    );

    // Local host-qualified `--workspace` paired with local `--owner-workspace` also stays local.
    let by_qualified_ws = routed.json_with(
        &native_args(
            Some(&local_qualified),
            "--owner-workspace local-ws",
            &seeded.candidate,
            &seeded.base,
            1,
            "local-k1",
        ),
        OPERATOR,
    );
    assert_eq!(
        assert_retry_reply(&by_qualified_ws, &local_id, false, None),
        run_id
    );
    routed.assert_nothing_dialed("local selectors must stay local");

    // Second local task checks local-qualified `--owner-workspace` on a fresh retry too.
    let second_routed = Routed::new();
    let second_local = &second_routed.local_runtime;
    let second_id = add_task(second_local, "second local retry");
    let second_seeded = seed_stopped_handoff(second_local, &second_id);
    let second_ws_id = second_local
        .base()
        .workspace_id()
        .expect("second local workspace id");
    let second_qualified = format!("{}/{second_ws_id}", second_routed.fleet.local.machine_id);
    second_routed.take_remote_argv();
    let second_reply = second_routed.json_with(
        &native_args(
            None,
            &format!("--owner-workspace {second_qualified}"),
            &second_seeded.candidate,
            &second_seeded.base,
            1,
            "local-k2",
        ),
        OPERATOR,
    );
    let second_run_id = assert_retry_reply(&second_reply, &second_id, true, None);
    wait_for_landing_worker(second_local, &second_run_id);
    second_routed.assert_nothing_dialed("local qualified owner must stay local");
}

fn check_alias_and_forward_warnings() {
    let routed = Routed::new();
    let selector = routed.bravo_selector();
    let (_, bravo_ws_id) = selector
        .split_once('/')
        .expect("host-qualified bravo selector");
    let local = &routed.local_runtime;
    let owner = &routed.remote_runtime;
    let local_id = &routed.local_task;
    let owner_id = &routed.remote_task;
    let owner_seeded = seed_stopped_handoff(owner, owner_id);
    let _local_seeded = seed_stopped_handoff(local, local_id);
    let local_before = RetryState::read(local, local_id);

    let rename = ["workspace", "rename", "bravo-ws", "bravo-renamed", "--json"];
    let renamed = routed
        .fleet
        .orbit_in(&routed.bravo.home, &routed.bravo.repo(), &rename)
        .envs(OPERATOR.iter().copied())
        .output()
        .expect("rename on bravo");
    super::expect_ok(renamed, &rename);

    let expected_host = Some(("bravo", routed.bravo.machine_id.as_str()));
    let expected_warning =
        "warning: host 'bravo': workspace 'bravo-ws' was renamed to 'bravo-renamed'";

    // Qualified remote `--owner-workspace` accepts the owner's live workspace name
    // as `--workspace` without a forwarding warning.
    let by_name = routed.ok_with(
        &native_args(
            Some("bravo-renamed"),
            &format!("--owner-workspace {selector}"),
            &owner_seeded.candidate,
            &owner_seeded.base,
            1,
            "alias-k1",
        ),
        OPERATOR,
    );
    let by_name_json = super::parse(&by_name.stdout, &"qualified owner with live name");
    let run_id = assert_retry_reply(&by_name_json, owner_id, true, expected_host);
    let by_name_stderr = super::err(&by_name);
    assert!(
        !by_name_stderr.contains("was renamed to"),
        "live workspace name must not warn: {by_name_stderr}"
    );
    wait_for_landing_worker(owner, &run_id);

    // Qualified remote `--owner-workspace` accepts the bare `ws_*` ID as `--workspace`.
    let by_id = routed.ok_with(
        &native_args(
            Some(bravo_ws_id),
            &format!("--owner-workspace {selector}"),
            &owner_seeded.candidate,
            &owner_seeded.base,
            1,
            "alias-k1",
        ),
        OPERATOR,
    );
    let by_id_json = super::parse(&by_id.stdout, &"qualified owner with bare ws_* id");
    assert_eq!(
        assert_retry_reply(&by_id_json, owner_id, false, expected_host),
        run_id
    );
    let by_id_stderr = super::err(&by_id);
    assert!(
        !by_id_stderr.contains("was renamed to"),
        "bare ws_* id must not warn: {by_id_stderr}"
    );

    // Every routed form raises the usual forwarding warning for a retired name.
    for (label, global_ws, selection) in [
        (
            "host flag with retired --workspace",
            "bravo-ws",
            "--host bravo --owner-workspace bravo-renamed".to_string(),
        ),
        (
            "qualified owner with retired --workspace",
            "bravo-ws",
            format!("--owner-workspace {selector}"),
        ),
        (
            "qualified --workspace with retired owner",
            selector.as_str(),
            "--owner-workspace bravo-ws".to_string(),
        ),
    ] {
        let forwarded = routed.ok_with(
            &native_args(
                Some(global_ws),
                &selection,
                &owner_seeded.candidate,
                &owner_seeded.base,
                1,
                "alias-k1",
            ),
            OPERATOR,
        );
        let reply = super::parse(&forwarded.stdout, &label);
        assert_eq!(
            assert_retry_reply(&reply, owner_id, false, expected_host),
            run_id,
            "{label}"
        );
        super::has(&super::err(&forwarded), expected_warning, label);
    }

    assert_eq!(latest_attempt(owner).attempt, 2);
    assert_eq!(RetryState::read(local, local_id), local_before);
}

fn check_dashboard(routed: &Routed, seeded: &SeededHandoff, before: &RetryState) {
    let runtime = &routed.local_runtime;
    let id = &routed.local_task;
    let workspace = runtime.base().workspace_id().expect("local workspace ID");
    let dashboard = Dashboard::start(&routed.fleet, true);
    let uri = format!("/api/distributed/handoffs/{HANDOFF}/retry?workspace={workspace}");
    let send = |candidate: &str, attempt: u32, request_key: &str| {
        dashboard.send(
            "POST",
            &uri,
            Some(json!({
                "expected_candidate_commit": candidate,
                "expected_base_commit": seeded.base,
                "expected_latest_attempt": attempt,
                "expected_latest_state": "stopped",
                "reason": REASON,
                "request_key": request_key,
            })),
        )
    };

    let (stale_status, stale_body) = send(&seeded.base, 1, "http-stale-cand");
    assert_eq!(stale_status, 409, "{stale_body}");
    assert_eq!(stale_body["code"], "stale_claim", "{stale_body}");
    assert_eq!(&RetryState::read(runtime, id), before);

    let (stale_att_status, stale_att_body) = send(&seeded.candidate, 2, "http-stale-att");
    assert_eq!(stale_att_status, 409, "{stale_att_body}");
    assert_eq!(stale_att_body["code"], "stale_claim", "{stale_att_body}");
    assert_eq!(&RetryState::read(runtime, id), before);

    let (ok_status, ok_body) = send(&seeded.candidate, 1, "http-retry-1");
    assert_eq!(ok_status, 200, "{ok_body}");
    assert_eq!(ok_body["ok"], true, "{ok_body}");
    assert_eq!(ok_body["result"]["handoff_id"], HANDOFF, "{ok_body}");
    assert_eq!(ok_body["result"]["task_id"], id.as_str(), "{ok_body}");
    assert_eq!(ok_body["result"]["attempt"], 2, "{ok_body}");
    assert_eq!(ok_body["result"]["submitted"], true, "{ok_body}");
    let run_id = ok_body["result"]["run_id"]
        .as_str()
        .expect("HTTP run_id")
        .to_string();
    wait_for_landing_worker(runtime, &run_id);

    let (replay_status, replay_body) = send(&seeded.candidate, 1, "http-retry-1");
    assert_eq!(replay_status, 200, "{replay_body}");
    assert_eq!(replay_body["ok"], true, "{replay_body}");
    assert_eq!(replay_body["result"]["run_id"], run_id, "{replay_body}");
    assert_eq!(replay_body["result"]["submitted"], false, "{replay_body}");
}
