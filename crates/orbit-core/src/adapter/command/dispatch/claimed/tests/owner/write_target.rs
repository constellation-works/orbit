//! A claimed artifact read that names a write-target field is refused with the
//! ordinary registry's inline-result and CLI export recovery, on the local
//! claim check and on the coordinator. The closed allowlist, path checks and
//! a valid inline read stay as they are [ORB-42493].

use orbit_common::Env;
use orbit_engine::PluginBrokerHandle;
use orbit_types::tool::WorkerInvocation;
use orbit_types::workflow::REVIEW_MANIFEST_ARTIFACT;
use serde_json::{Value, json};

use super::broker::SHOW;
use crate::adapter::command::dispatch::claimed::owner::{
    ClaimedOwnerCall, ClaimedOwnerRoute, bridge_claimed_owner_call, bridge_through,
};
use crate::adapter::command::dispatch::claimed::tests::review::{FOLLOWER, Fixture, GET, TASK};
use crate::adapter::command::dispatch::execute::ToolEntryPoint;

const WRITE_TARGETS: &[&str] = &[
    "out",
    "output",
    "output_path",
    "dest_path",
    "dest",
    "destination",
    "destination_path",
    "save_path",
    "target_path",
];

const EXPORT_ROUTE: &str = "orbit task artifact get <id> <path> --out <file>";

fn local_binding(fixture: &Fixture) -> WorkerInvocation {
    WorkerInvocation {
        owner_machine_id: FOLLOWER.into(),
        ..fixture.binding.clone()
    }
}

fn refusal(route: Option<ClaimedOwnerRoute>) -> String {
    match route {
        Some(ClaimedOwnerRoute::Refused(error)) => error.to_string(),
        Some(ClaimedOwnerRoute::Forwarded(Err(error))) => error.to_string(),
        other => panic!("expected a refusal: {other:?}"),
    }
}

fn operation_call(
    fixture: &Fixture,
    socket: Option<&std::path::Path>,
    binding: &WorkerInvocation,
    name: &str,
    input: &Value,
) -> Option<ClaimedOwnerRoute> {
    bridge_through(
        socket,
        &fixture.global_root,
        ClaimedOwnerCall {
            binding: Some(binding),
            process_machine_id: Some(FOLLOWER),
            name,
            input,
            cwd: &fixture.worktree,
            workspace_root: &fixture.worktree,
            entry_point: ToolEntryPoint::Cli,
        },
    )
}

fn family_get(
    env: &Env,
    fixture: &Fixture,
    binding: &WorkerInvocation,
    input: &Value,
) -> Option<ClaimedOwnerRoute> {
    bridge_claimed_owner_call(
        env,
        &fixture.global_root,
        ClaimedOwnerCall {
            binding: Some(binding),
            process_machine_id: Some(FOLLOWER),
            name: "orbit.task.artifact",
            input,
            cwd: &fixture.worktree,
            workspace_root: &fixture.worktree,
            entry_point: ToolEntryPoint::Cli,
        },
    )
}

fn with_field(field: &str) -> Value {
    let mut input = json!({"id": TASK, "path": "notes.md"});
    input[field] = json!("a.bin");
    input
}

fn assert_export_refusal(case: &str, error: &str, field: &str) {
    assert!(
        error.contains(&format!("does not accept `{field}`")),
        "{case} must name `{field}`: {error}"
    );
    assert!(
        error.contains("accepted fields are `id`, `path`, `model`"),
        "{case} must keep the closed allowlist: {error}"
    );
    assert!(
        error.contains("returns the artifact inline") && error.contains(EXPORT_ROUTE),
        "{case} must explain inline retrieval and the CLI export: {error}"
    );
}

fn assert_no_export(case: &str, error: &str) {
    assert!(
        !error.contains("returns the artifact inline") && !error.contains("--out"),
        "{case} must keep its existing refusal, got the export recovery: {error}"
    );
}

fn owner_calls(fixture: &Fixture) -> usize {
    fixture.owner.calls.lock().unwrap().len()
}

#[test]
fn claimed_artifact_reads_explain_write_target_export_and_keep_other_refusals() {
    let fixture = Fixture::new();
    let broker = fixture.serve("agent_implement");
    fixture.owner.hold("notes.md", b"notes");
    let env = Env::from_vars([("ORBIT_PLUGIN_BROKER", broker.socket_path().as_os_str())]);
    let local = local_binding(&fixture);
    let socket = broker.socket_path().to_path_buf();

    for field in WRITE_TARGETS {
        let input = with_field(field);
        let remote = refusal(operation_call(
            &fixture,
            Some(socket.as_path()),
            &fixture.binding,
            GET,
            &input,
        ));
        assert_export_refusal(&format!("coordinator `{field}`"), &remote, field);
        let on_owner = refusal(operation_call(
            &fixture,
            Some(socket.as_path()),
            &local,
            GET,
            &input,
        ));
        assert_export_refusal(&format!("local claim `{field}`"), &on_owner, field);
    }

    let family_input = json!({
        "action": "get",
        "id": TASK,
        "path": "notes.md",
        "destination_path": "a.bin",
    });
    let family = refusal(family_get(&env, &fixture, &fixture.binding, &family_input));
    assert_export_refusal("coordinator family get", &family, "destination_path");
    let family_local = refusal(family_get(&env, &fixture, &local, &family_input));
    assert_export_refusal("local family get", &family_local, "destination_path");

    let mut review = with_field("out");
    review["path"] = json!(REVIEW_MANIFEST_ARTIFACT);
    let review_remote = refusal(operation_call(
        &fixture,
        Some(socket.as_path()),
        &fixture.binding,
        GET,
        &review,
    ));
    assert_export_refusal("coordinator review artifact", &review_remote, "out");
    let review_local = refusal(operation_call(
        &fixture,
        Some(socket.as_path()),
        &local,
        GET,
        &review,
    ));
    assert_export_refusal("local review artifact", &review_local, "out");
    assert_eq!(
        owner_calls(&fixture),
        0,
        "a write-target refusal never reaches the owner"
    );

    let unrelated = with_field("foo");
    for (case, binding) in [("coordinator", &fixture.binding), ("local claim", &local)] {
        let error = refusal(operation_call(
            &fixture,
            Some(socket.as_path()),
            binding,
            GET,
            &unrelated,
        ));
        assert!(
            error.contains("does not accept `foo`"),
            "{case} must still name an unrelated field: {error}"
        );
        assert_no_export(case, &error);
    }

    // An unrelated field listed before the write target must not hide its
    // recovery: the refusal names the write target, not the first extra field
    // in request order [ORB-42541]. `foo` precedes `out` in insertion order,
    // which serde_json keeps (`preserve_order`).
    let mixed = json!({"id": TASK, "path": "notes.md", "foo": "x", "out": "a.bin"});
    for (case, binding) in [
        ("coordinator mixed", &fixture.binding),
        ("local claim mixed", &local),
    ] {
        let error = refusal(operation_call(
            &fixture,
            Some(socket.as_path()),
            binding,
            GET,
            &mixed,
        ));
        assert_export_refusal(case, &error, "out");
    }
    let family_mixed = json!({
        "action": "get",
        "id": TASK,
        "path": "notes.md",
        "foo": "x",
        "destination_path": "a.bin",
    });
    let family_error = refusal(family_get(&env, &fixture, &fixture.binding, &family_mixed));
    assert_export_refusal(
        "coordinator family mixed",
        &family_error,
        "destination_path",
    );
    let family_local_error = refusal(family_get(&env, &fixture, &local, &family_mixed));
    assert_export_refusal(
        "local family mixed",
        &family_local_error,
        "destination_path",
    );

    let show = json!({"id": TASK, "out": "a.bin"});
    for (case, binding) in [
        ("coordinator show", &fixture.binding),
        ("local show", &local),
    ] {
        let error = refusal(operation_call(
            &fixture,
            Some(socket.as_path()),
            binding,
            SHOW,
            &show,
        ));
        assert!(
            error.contains("does not accept `out`"),
            "{case} must still refuse `out`: {error}"
        );
        assert_no_export(case, &error);
    }

    let escaped = json!({"id": TASK, "path": "../notes.md"});
    for (case, binding) in [
        ("coordinator path", &fixture.binding),
        ("local path", &local),
    ] {
        let error = refusal(operation_call(
            &fixture,
            Some(socket.as_path()),
            binding,
            GET,
            &escaped,
        ));
        assert!(
            error.contains("claimed_owner_bridge_refused")
                && error.contains("the artifact path is not the task's own"),
            "{case}: {error}"
        );
        assert_no_export(case, &error);
    }

    let other_task = json!({"id": "TSO-2", "path": REVIEW_MANIFEST_ARTIFACT});
    for (case, binding) in [
        ("coordinator other review", &fixture.binding),
        ("local other review", &local),
    ] {
        let error = refusal(operation_call(
            &fixture,
            Some(socket.as_path()),
            binding,
            GET,
            &other_task,
        ));
        assert!(
            error.contains("claimed_owner_bridge_refused")
                && error.contains("a task other than the claimed task"),
            "{case}: {error}"
        );
        assert_no_export(case, &error);
    }

    let alias = json!({"id": TASK, "task_id": TASK, "path": "notes.md", "out": "a.bin"});
    let alias_error = refusal(operation_call(
        &fixture,
        Some(socket.as_path()),
        &fixture.binding,
        GET,
        &alias,
    ));
    assert!(
        alias_error.contains("alias of `id`"),
        "id and task_id still conflict before the export recovery: {alias_error}"
    );
    assert_no_export("alias conflict", &alias_error);
    assert_eq!(
        owner_calls(&fixture),
        0,
        "refusals still stop before the owner"
    );

    let read = fixture
        .forwarded(&broker, GET, json!({"id": TASK, "path": "notes.md"}))
        .expect("a valid inline read reaches the owner");
    assert_eq!(read["content"], "notes");
    let by_alias = fixture
        .forwarded(
            &broker,
            GET,
            json!({"task_id": TASK, "path": "notes.md", "model": "codex"}),
        )
        .expect("task_id and model stay accepted");
    assert_eq!(by_alias["content"], "notes");

    let family_read = family_get(
        &env,
        &fixture,
        &fixture.binding,
        &json!({"action": "get", "id": TASK, "path": "notes.md"}),
    );
    match family_read {
        Some(ClaimedOwnerRoute::Forwarded(Ok(value))) => assert_eq!(value["content"], "notes"),
        other => panic!("a family get without a write target still reads inline: {other:?}"),
    }

    let local_read = operation_call(
        &fixture,
        Some(socket.as_path()),
        &local,
        GET,
        &json!({"id": TASK, "path": "notes.md", "model": "codex"}),
    );
    assert!(
        local_read.is_none(),
        "a valid local read stays on the in-process owner route: {local_read:?}"
    );
}
