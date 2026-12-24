//! A claimed worker's owner calls between the nested `orbit`'s bridge and
//! [`RunDispatch`] over the broker's real socket, against an owner route that
//! records what reaches it (the claimed-review fixture).
//!
//! Admitted as a security invariant the boundary cannot reach on a host
//! without a confined Mac leaf: the broker's claim scope comes only from the
//! run's records, a refused or cross-task request never reaches the owner,
//! and inside a masked sandbox no call is attempted over SSH — a missing or
//! gone coordinator is the typed `owner_route_unavailable` instead.

use orbit_common::OrbitError;
use orbit_engine::PluginBrokerHandle;
use orbit_tools::OwnerCoordinator;
use orbit_types::tool::{ToolSessionContext, WorkerInvocation};
use orbit_types::workflow::{
    OWNER_ROUTE_UNAVAILABLE_ERROR_CODE, REVIEW_EVIDENCE_HOLD_ARTIFACT, REVIEW_GATE_ARTIFACT,
    REVIEW_MANIFEST_ARTIFACT, REVIEW_REPORT_ARTIFACT, REVIEW_REPORT_HISTORY_ARTIFACT,
};
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use crate::adapter::command::dispatch::brokered::RunDispatch;
use crate::adapter::command::dispatch::claimed::owner::bridge_claimed_owner_call;
use crate::adapter::command::dispatch::claimed::owner::{
    ClaimedOwnerCall, ClaimedOwnerRoute, bridge_through,
};
use crate::adapter::command::dispatch::claimed::tests::review::{
    FOLLOWER, Fixture, GET, PUT, TASK,
};
use crate::adapter::command::dispatch::execute::ToolEntryPoint;
use crate::adapter::command::execute_tool_command;
use crate::app::audit::list_audit_events;
use crate::runtime::Run;
use crate::runtime::plugin::broker::ForwardCallError::{BrokerAudit, CallerAudit};
use crate::runtime::plugin::broker::forward_call_with_status;
use crate::runtime::plugin::broker::{BrokerDispatch, BrokerRequest, EntryPoint};
use crate::runtime::plugin::paths::plugin_secret_store_dir;
use crate::runtime::plugin::sandbox_mask::PLUGIN_MASK_SENTINEL_FILE;

pub(super) const SHOW: &str = "orbit.task.show";

const ADD: &str = "orbit.task.add";

const FRICTION: &str = "orbit.friction.add";

/// The owner's side of the claim route over a real task store: the owner's
/// public task tools on this fixture's disposable store, under the binding's
/// workspace as the owner's routing pins it.
pub(super) struct TaskOwner {
    runtime: Run,
    pub(super) calls: AtomicUsize,
}

impl TaskOwner {
    pub(super) fn over(runtime: &Run) -> Self {
        Self {
            runtime: crate::runtime::without_worker_routing(runtime),
            calls: AtomicUsize::new(0),
        }
    }

    pub(super) fn execute(&self, tool: &str, mut input: Value) -> Result<Value, OrbitError> {
        // Stand in for the owner's workspace routing, with the real tool
        // dispatch and stored task on this fixture's disposable owner store.
        // Like the owner's MCP route, a family action re-enters as its family.
        input["workspace"] = json!(self.runtime.base().workspace_id()?);
        let (tool, input) = orbit_types::tool::tool_family_call(tool, input);
        execute_tool_command(&self.runtime, &tool, input, None, None)
    }

    pub(super) fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl OwnerCoordinator for TaskOwner {
    fn call(
        &self,
        name: &str,
        input: Value,
        session: ToolSessionContext,
    ) -> Result<Value, OrbitError> {
        let binding = session.worker_invocation.as_ref().unwrap();
        assert_eq!(input["workspace"], binding.owner_destination);
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.execute(name, input)
    }
}

fn spawned_from(target: &str) -> Value {
    json!([{"type": "spawned_from", "target": target}])
}

fn finding() -> Value {
    json!([{"type": "spawned_from", "target": TASK},
           {"type": "regression_from", "target": "TSO-2"}])
}

/// Stand in for the agent sandbox's mask: the Linux sentinel over the plugin
/// secret store.
pub(super) fn mask(fixture: &Fixture) {
    let sentinel = plugin_secret_store_dir(&fixture.global_root).join(PLUGIN_MASK_SENTINEL_FILE);
    std::fs::create_dir_all(sentinel.parent().unwrap()).unwrap();
    std::fs::write(&sentinel, b"masked").unwrap();
}

pub(super) fn refused(route: Option<ClaimedOwnerRoute>) -> OrbitError {
    match route {
        Some(ClaimedOwnerRoute::Refused(error)) => error,
        other => panic!("refused before the broker: {other:?}"),
    }
}

fn route_unavailable(error: &OrbitError) -> bool {
    matches!(error, OrbitError::RemoteTool { code, payload, .. }
        if code.as_str() == OWNER_ROUTE_UNAVAILABLE_ERROR_CODE
            && payload["code"] == OWNER_ROUTE_UNAVAILABLE_ERROR_CODE)
}

#[test]
fn recovery_spawned_tool_inherits_the_claimed_owner_broker() {
    let fixture = Fixture::new();
    mask(&fixture);
    let broker = fixture.serve("step_failure_recovery");
    let parent = orbit_common::EnvSnapshot::from_vars([(
        "ORBIT_PLUGIN_BROKER",
        broker.socket_path().as_os_str(),
    )]);
    let child = orbit_common::EnvSnapshot::from_vars(
        orbit_common::security::child_env::allowlisted_child_env(&parent, &[], &[]),
    );
    let input = json!({"action": "add", "body": "validation failed", "during_task": TASK});
    let route = bridge_claimed_owner_call(
        &child,
        &fixture.global_root,
        ClaimedOwnerCall {
            binding: Some(&fixture.binding),
            process_machine_id: Some(FOLLOWER),
            name: "orbit.friction",
            input: &input,
            cwd: &fixture.worktree,
            workspace_root: &fixture.worktree,
            entry_point: ToolEntryPoint::Cli,
        },
    );
    match route {
        Some(ClaimedOwnerRoute::Forwarded(Ok(_))) => {}
        other => panic!("recovery friction must reach the owner: {other:?}"),
    }
    let calls = fixture.owner.calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0, FRICTION);
}

#[test]
fn every_allowlisted_owner_call_reaches_the_owner_through_the_broker_on_the_claim() {
    let fixture = Fixture::new();
    let broker = fixture.serve("agent_implement");
    let evidence = fixture.worktree.join(".orbit/tmp/evidence.json");
    std::fs::write(&evidence, br#"{"checked": true}"#).unwrap();
    fixture.owner.hold("notes.md", b"notes");
    let workspace = fixture.binding.owner_destination.clone();

    let calls = [
        (
            SHOW,
            json!({"id": TASK, "fields": ["status"], "workspace": workspace}),
        ),
        (
            ADD,
            json!({"title": "Follow-up", "description": "Found while working.",
                   "complexity": "low", "relations": spawned_from(TASK), "model": "codex"}),
        ),
        // The broker holds no copy of the claimed task, so a finding's
        // `regression_from` crosses it beside `spawned_from`; the owner decides
        // whether the claimed task files findings [ORB-14792].
        (
            ADD,
            json!({"title": "Finding", "description": "Found in review.",
                   "complexity": "low", "relations": finding(), "model": "codex"}),
        ),
        (
            FRICTION,
            json!({"body": "The route was slow.", "model": "codex", "during_task": TASK}),
        ),
        (GET, json!({"id": TASK, "path": "notes.md"})),
        (
            PUT,
            json!({"id": TASK, "path": "evidence.json", "source_path": evidence, "model": "codex"}),
        ),
        ("orbit.task.list", json!({"fields": ["id", "title"]})),
        (
            "orbit.search",
            json!({"query": "owner backlog", "kind": "task"}),
        ),
    ];
    for (name, input) in calls.clone() {
        fixture
            .forwarded(&broker, name, input)
            .unwrap_or_else(|error| panic!("{name} reaches the owner: {error}"));
    }

    let received = fixture.owner.calls.lock().unwrap().clone();
    assert_eq!(
        received
            .iter()
            .map(|(name, ..)| name.as_str())
            .collect::<Vec<_>>(),
        calls.iter().map(|(name, _)| *name).collect::<Vec<_>>(),
        "each call reaches the owner once, in order"
    );
    for (name, input, session) in &received {
        assert_eq!(
            session.worker_invocation.as_ref(),
            Some(&fixture.binding),
            "{name} rides the claim's binding"
        );
        assert_eq!(input["workspace"], fixture.binding.owner_destination);
        assert!(input.get("source_path").is_none(), "{name}: {input}");
    }
    assert_eq!(received[1].1["relations"], spawned_from(TASK));
    assert_eq!(received[2].1["relations"], finding());
    let put = &received[5].1;
    assert_eq!(put["artifacts"][0]["path"], "evidence.json");
    let content: Vec<u8> = serde_json::from_value(put["artifacts"][0]["content"].clone()).unwrap();
    assert_eq!(content, br#"{"checked": true}"#);

    let rows = list_audit_events(fixture.runtime.stored(), None, None, None, None, 50).unwrap();
    for (name, _) in &calls {
        assert!(
            rows.iter().any(|row| row.brokered
                && row.tool_name.as_deref() == Some(*name)
                && row.task_id.as_deref() == Some(TASK)
                && row.activity_id.as_deref() == Some("agent_implement")),
            "the broker audits {name}: {rows:?}"
        );
    }
}

#[test]
fn the_broker_refuses_cross_task_and_unlisted_calls_without_reaching_the_owner() {
    let fixture = Fixture::new();
    let broker = fixture.serve("agent_implement");
    let (report, _) = fixture.report("report.json", "any-attempt");
    let cases = [
        (
            "federated search",
            "orbit.search",
            json!({"query": "backlog", "workspaces": ["ws_other"]}),
        ),
        (
            "all-workspace search",
            "orbit.search",
            json!({"query": "backlog", "allWorkspaces": "true"}),
        ),
        (
            "a caller-supplied view",
            SHOW,
            json!({"id": "TSO-2", "view": "bounded"}),
        ),
        (
            "an internal projection",
            SHOW,
            json!({"id": TASK, "_worker_read": "tasks"}),
        ),
        (
            "a task spawned from nothing",
            ADD,
            json!({"title": "t", "description": "d", "complexity": "low"}),
        ),
        (
            "a task spawned from another task",
            ADD,
            json!({"title": "t", "description": "d", "complexity": "low",
                   "relations": spawned_from("TSO-2")}),
        ),
        (
            "a finding not spawned from the claimed task",
            ADD,
            json!({"title": "t", "description": "d", "complexity": "low",
                   "relations": [{"type": "regression_from", "target": "TSO-2"}]}),
        ),
        (
            "a task that also blocks another",
            ADD,
            json!({"title": "t", "description": "d", "complexity": "low",
                   "relations": [{"type": "spawned_from", "target": TASK},
                                 {"type": "blocks", "target": "TSO-2"}]}),
        ),
        (
            "friction during another task",
            FRICTION,
            json!({"body": "b", "model": "codex", "during_task": "TSO-2"}),
        ),
        (
            "friction naming another task",
            FRICTION,
            json!({"body": "b", "model": "codex", "task_id": "TSO-2"}),
        ),
        (
            "friction with an internal field",
            FRICTION,
            json!({"body": "b", "model": "codex", "_worker_read": "tasks"}),
        ),
        (
            "another task's artifact put",
            PUT,
            json!({"id": "TSO-2", "path": "notes.md", "source_path": report}),
        ),
        (
            "another workspace",
            GET,
            json!({"id": "TSO-2", "path": "notes.md", "workspace": "hm_owner/ws_other"}),
        ),
        (
            "a path outside the task's artifacts",
            GET,
            json!({"id": TASK, "path": "../TSO-2/notes.md"}),
        ),
        (
            "the gate's report outside the reviewer",
            PUT,
            json!({"id": TASK, "path": REVIEW_REPORT_ARTIFACT, "source_path": report}),
        ),
    ];
    for (case, name, input) in cases {
        let error = match fixture.call(Some(broker.socket_path()), name, input) {
            Some(ClaimedOwnerRoute::Forwarded(Err(error)))
            | Some(ClaimedOwnerRoute::Refused(error)) => error.to_string(),
            other => panic!("{case} must be refused before reaching the owner: {other:?}"),
        };
        assert!(
            error.contains("bridge_refused")
                || error.contains("does not accept")
                || error.contains("workspace binding mismatch"),
            "{case}: {error}"
        );
    }

    // What no nested `orbit` sends: a coordination tool outside the list.
    let serving = RunDispatch::new(fixture.runtime.clone(), fixture.run("agent_implement"));
    for (tool, input) in [
        ("orbit.task.update", json!({"id": TASK, "status": "done"})),
        ("orbit.task.requeue", json!({"id": TASK})),
        (
            "orbit.auto_task.update",
            json!({"name": "audit", "enabled": false}),
        ),
        (
            "orbit.friction.update",
            json!({"id": "F-1", "status": "resolved"}),
        ),
    ] {
        let refused = serving.call(
            BrokerRequest {
                tool: tool.into(),
                input,
                cwd: fixture.worktree.clone(),
                workspace: None,
                entry_point: EntryPoint::Cli,
                dry_run: false,
                call_key: None,
            },
            std::process::id(),
            Arc::new(AtomicBool::new(false)),
        );
        assert!(refused.is_err(), "{tool}: {refused:?}");
    }
    assert!(
        fixture.owner.calls.lock().unwrap().is_empty(),
        "nothing refused reaches the owner"
    );

    // A run whose task is not the claimed task carries nothing.
    let mut other = fixture.run("agent_implement");
    other.task_id = Some("TSO-2".into());
    let refused = RunDispatch::new(fixture.runtime.clone(), other).call(
        BrokerRequest {
            tool: SHOW.into(),
            input: json!({"id": TASK}),
            cwd: fixture.worktree.clone(),
            workspace: None,
            entry_point: EntryPoint::Cli,
            dry_run: false,
            call_key: None,
        },
        std::process::id(),
        Arc::new(AtomicBool::new(false)),
    );
    assert!(
        refused
            .unwrap_err()
            .to_string()
            .contains("the run's task is not the claimed task")
    );
    assert!(fixture.owner.calls.lock().unwrap().is_empty());

    // A broker running on another execution machine cannot use this binding.
    let foreign = crate::runtime::with_automation_machine_identity(
        fixture.runtime.clone(),
        Some("other-machine".into()),
    );
    let denied = RunDispatch::new(foreign.clone(), fixture.run("step_failure_recovery")).call(
        BrokerRequest {
            tool: FRICTION.into(),
            input: json!({"body": "b", "during_task": TASK}),
            cwd: fixture.worktree.clone(),
            workspace: None,
            entry_point: EntryPoint::Cli,
            dry_run: false,
            call_key: None,
        },
        std::process::id(),
        Arc::new(AtomicBool::new(false)),
    );
    assert!(denied.is_err(), "foreign machine must be refused");
    assert!(fixture.owner.calls.lock().unwrap().is_empty());
}

#[test]
fn the_nested_orbit_keeps_other_routes_outside_a_masked_sandbox() {
    let fixture = Fixture::new();
    let input = json!({"id": TASK});

    // Not a coordination tool, or no remote owner: the existing route.
    assert!(!crate::runtime::is_coordination_tool("orbit.codebase"));
    assert!(fixture.call(None, "orbit.codebase", json!({})).is_none());
    let local_owner = WorkerInvocation {
        owner_machine_id: FOLLOWER.into(),
        ..fixture.binding.clone()
    };
    for binding in [Some(&local_owner), None] {
        assert!(
            bridge_through(
                None,
                &fixture.global_root,
                ClaimedOwnerCall {
                    binding,
                    process_machine_id: Some(FOLLOWER),
                    name: SHOW,
                    input: &input,
                    cwd: &fixture.worktree,
                    workspace_root: &fixture.worktree,
                    entry_point: ToolEntryPoint::Cli,
                },
            )
            .is_none(),
            "an owner on this machine, or an unbound caller, is reached directly"
        );
    }
    // An unsandboxed worker without a broker reaches its owner itself, for
    // any coordination tool.
    assert!(fixture.call(None, SHOW, input).is_none());
    assert!(
        fixture
            .call(None, "orbit.task.update", json!({"id": TASK}))
            .is_none()
    );
}

#[test]
fn inside_a_masked_sandbox_no_owner_call_falls_back_to_ssh() {
    let fixture = Fixture::new();
    mask(&fixture);

    // Without a broker, an allowlisted call is the typed unavailable route.
    for (name, input) in [
        (SHOW, json!({"id": TASK})),
        (FRICTION, json!({"body": "b", "model": "codex"})),
        (GET, json!({"id": TASK, "path": "notes.md"})),
    ] {
        let error = refused(fixture.call(None, name, input));
        assert!(route_unavailable(&error), "{name}: {error}");
        assert!(
            error.to_string().contains("ORBIT_PLUGIN_BROKER is not set"),
            "{error}"
        );
    }
    // A broker that has shut down is the same typed failure.
    let broker = fixture.serve("agent_implement");
    let socket = broker.socket_path().to_path_buf();
    drop(broker);
    let error = refused(fixture.call(Some(&socket), SHOW, json!({"id": TASK})));
    assert!(route_unavailable(&error), "{error}");
    assert!(
        error
            .to_string()
            .contains("could not reach this run's coordinator"),
        "{error}"
    );

    // A coordination tool the broker does not carry is refused, with or
    // without a broker, and is never sent to it.
    let broker = fixture.serve("agent_implement");
    for socket in [None, Some(broker.socket_path())] {
        let error = refused(fixture.call(socket, "orbit.task.update", json!({"id": TASK})));
        assert!(
            matches!(&error, OrbitError::CapabilityDenied(reason)
                if reason.starts_with("claimed_owner_bridge_refused")),
            "{error}"
        );
    }

    // The owner route stood in for SSH: none of it was attempted.
    assert!(fixture.owner.calls.lock().unwrap().is_empty());
}

#[test]
fn a_source_the_nested_orbit_may_not_read_is_refused_before_the_broker() {
    let fixture = Fixture::new();
    // A link out of the workspace, and a file over the artifact limit.
    let outside = fixture.global_root.join("outside.json");
    std::fs::write(&outside, b"{}").unwrap();
    let link = fixture.worktree.join(".orbit/tmp/link.json");
    std::os::unix::fs::symlink(&outside, &link).unwrap();
    let oversize = fixture.worktree.join(".orbit/tmp/oversize.json");
    std::fs::write(&oversize, vec![b' '; 1024 * 1024 + 1]).unwrap();
    let broker = fixture.serve("agent_implement");
    for path in [link, oversize] {
        refused(fixture.call(
            Some(broker.socket_path()),
            PUT,
            json!({"id": TASK, "path": "evidence.json", "source_path": path}),
        ));
    }
    assert!(fixture.owner.calls.lock().unwrap().is_empty());
}

/// A call sent to the broker's socket as the sandboxed agent itself can send
/// it, bypassing the nested `orbit` and whatever it would prepare.
pub(in crate::adapter::command::dispatch::claimed::tests) fn raw_call(
    fixture: &Fixture,
    socket: &std::path::Path,
    name: &str,
    input: Value,
) -> Result<Value, String> {
    forward_call_with_status(socket, name, input, &fixture.worktree, None, "cli").map_err(|error| {
        match error {
            BrokerAudit(error) | CallerAudit(error) => error.to_string(),
        }
    })
}

/// The broker decides on the artifact path the owner would store, not the
/// raw string: ` review-gate.json` is stored as `review-gate.json`, so a
/// check on the raw name let a non-reviewer forge the gate's certificate.
#[test]
fn a_review_artifact_path_in_any_spelling_is_refused_to_a_non_reviewer_without_reaching_the_owner()
{
    use base64::Engine as _;

    let fixture = Fixture::new();
    let broker = fixture.serve("agent_implement");
    let forged = base64::engine::general_purpose::STANDARD.encode(br#"{"verdict":"approve"}"#);
    let spellings = |name: &str| {
        [
            format!(" {name}"),
            format!("{name} "),
            format!("\t{name}"),
            format!("{name}\t"),
            format!("\n{name}"),
            format!("{name}\n"),
            format!("./{name}"),
            format!("./ {name}"),
            format!(" ./\t./{name}/"),
            name.to_ascii_uppercase(),
        ]
    };
    for name in [
        REVIEW_GATE_ARTIFACT,
        REVIEW_MANIFEST_ARTIFACT,
        REVIEW_EVIDENCE_HOLD_ARTIFACT,
        REVIEW_REPORT_ARTIFACT,
        REVIEW_REPORT_HISTORY_ARTIFACT,
    ] {
        for path in spellings(name) {
            for (tool, input) in [
                (
                    PUT,
                    json!({"id": TASK, "path": path, "content_base64": forged}),
                ),
                (GET, json!({"id": TASK, "path": path})),
            ] {
                let refused = raw_call(&fixture, broker.socket_path(), tool, input)
                    .expect_err(&format!("{tool} {path:?} is refused"));
                assert!(
                    refused.contains("claimed_review_bridge_refused")
                        && refused.contains("before-PR reviewer"),
                    "{tool} {path:?} takes the reviewer-only path: {refused}"
                );
            }
        }
    }
    assert!(
        fixture.owner.calls.lock().unwrap().is_empty(),
        "no spelling of a review artifact reaches the owner"
    );

    // An ordinary artifact reaches the owner under the canonical path the
    // broker checked.
    raw_call(
        &fixture,
        broker.socket_path(),
        PUT,
        json!({"id": TASK, "path": " ./notes//./evidence.json\n", "content_base64": forged}),
    )
    .unwrap();
    fixture.owner.hold("notes/evidence.json", b"{}");
    raw_call(
        &fixture,
        broker.socket_path(),
        GET,
        json!({"id": TASK, "path": "\tnotes//evidence.json"}),
    )
    .unwrap();
    let calls = fixture.owner.calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].1["artifacts"][0]["path"], "notes/evidence.json");
    assert_eq!(calls[1].1["path"], "notes/evidence.json");
}

/// The running reviewer's attempt scope sees the canonical path too: a
/// spelled-out gate artifact is refused, and its report is attached under
/// the contract's own name.
#[test]
fn the_reviewer_scope_decides_on_and_forwards_the_canonical_path() {
    use base64::Engine as _;

    let fixture = Fixture::new();
    let broker = fixture.serve("agent_review_repair");
    let (_, report) = fixture.report("report.json", &fixture.attempt_id);
    let encoded = base64::engine::general_purpose::STANDARD.encode(&report);
    for path in [
        format!(" {REVIEW_GATE_ARTIFACT}"),
        format!("\t{REVIEW_MANIFEST_ARTIFACT}"),
        format!("{REVIEW_EVIDENCE_HOLD_ARTIFACT}\n"),
    ] {
        let refused = raw_call(
            &fixture,
            broker.socket_path(),
            PUT,
            json!({"id": TASK, "path": path, "content_base64": encoded}),
        )
        .unwrap_err();
        assert!(
            refused.contains(&format!("carries only `{REVIEW_REPORT_ARTIFACT}`")),
            "{path:?}: {refused}"
        );
    }
    assert!(fixture.owner.puts().is_empty());

    raw_call(
        &fixture,
        broker.socket_path(),
        PUT,
        json!({"id": TASK, "path": format!(" ./{REVIEW_REPORT_ARTIFACT}\t"), "content_base64": encoded}),
    )
    .unwrap();
    let puts = fixture.owner.puts();
    assert_eq!(puts.len(), 1);
    assert_eq!(puts[0]["artifacts"][0]["path"], REVIEW_REPORT_ARTIFACT);
}

/// An owner call whose answer is lost after the host acted leaves the caller
/// with an unknown outcome and no retry advice, while the owner received the
/// call once and the host wrote its one row and holds no reservation.
#[test]
fn an_owner_call_whose_answer_is_lost_after_the_host_acted_is_an_unknown_outcome() {
    use crate::test_support::broker_relay::AnswerDroppingRelay;

    let fixture = Fixture::new();
    let broker = fixture.serve("agent_implement");
    let relay_path = fixture.global_root.join("relay.sock");
    let _relay =
        AnswerDroppingRelay::start(&relay_path, broker.socket_path(), AnswerDroppingRelay::call);

    let error = refused(fixture.call(
        Some(&relay_path),
        ADD,
        json!({"title": "Follow-up", "description": "Found while working.",
               "complexity": "low", "relations": spawned_from(TASK), "model": "codex"}),
    ));

    let message = error.to_string();
    assert!(
        matches!(error, OrbitError::OutcomeUnknown { .. }) && message.contains("check its effect"),
        "{message}"
    );
    assert!(
        !message.contains("can be retried") && !message.contains("Nothing was changed"),
        "{message}"
    );
    assert_eq!(
        fixture.owner.calls.lock().unwrap().len(),
        1,
        "the owner received the call once"
    );
    let rows = list_audit_events(fixture.runtime.stored(), None, None, None, None, 50).unwrap();
    let host_rows: Vec<_> = rows
        .iter()
        .filter(|row| row.tool_name.as_deref() == Some(ADD))
        .collect();
    assert!(
        host_rows.len() == 1 && host_rows[0].brokered,
        "the host wrote one row: {rows:?}"
    );
    let held = fixture
        .runtime
        .stored()
        .stores()
        .host_store()
        .read()
        .unwrap()
        .audit_reservation()
        .list()
        .unwrap();
    assert!(
        held.iter().all(|held| held.reservation.tool_name != ADD),
        "{held:?}"
    );
}
