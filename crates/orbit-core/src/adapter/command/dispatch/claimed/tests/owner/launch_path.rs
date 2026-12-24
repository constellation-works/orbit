//! A claimed recovery agent's owner friction reaches the owner from every
//! launch path the agent uses, over the run's real broker socket.
//!
//! The provider starts with the run's own broker locator, taken from the
//! engine's provider launch ([`engine_provider_env`]); the fixture does not
//! supply it. Everything the agent runs inherits that
//! environment, except what a hop re-derives: the provider's own shell and
//! `orbit tool run` from it, the provider's MCP server (Codex forwards only
//! the managed binding names), and `proc.spawn`, whose child environment is
//! the allowlist applied to the caller's. Each hop's nested `orbit` makes the
//! same bridge call, so each is checked against the same owner record.
//!
//! Everything here runs in process, so it needs no process or sandbox of its
//! own. The real launches, which start a nested `orbit` and a `proc.spawn`
//! child in the agent sandbox, are `orbit-cli`'s
//! `claimed_recovery_launch_sandbox`.

use orbit_common::EnvSnapshot;
use orbit_common::security::child_env::{MCP_MANAGED_BINDING_ENV_VARS, PLUGIN_BROKER_ENV};
use orbit_config::ExecutionEnvPolicy;
use orbit_engine::PluginBrokerHandle;
use orbit_types::tool::WorkerInvocation;
use serde_json::{Value, json};
use std::path::Path;

use super::broker::mask;
use super::engine_launch::engine_provider_env;
use crate::adapter::command::dispatch::claimed::owner::{
    ClaimedOwnerCall, ClaimedOwnerRoute, bridge_claimed_owner_call,
};
use crate::adapter::command::dispatch::claimed::tests::review::{FOLLOWER, Fixture, TASK};
use crate::adapter::command::dispatch::execute::ToolEntryPoint;

const FRICTION: &str = "orbit.friction.add";

struct RecoveryLaunchPath<'a> {
    name: &'a str,
    env: &'a [(String, String)],
    entry_point: ToolEntryPoint,
}

/// A provider environment holding the run's broker, for the refusal checks
/// below, which probe the bridge and not the launch.
fn stand_in_env(socket: &Path) -> Vec<(String, String)> {
    let outer = EnvSnapshot::from_vars([("HOME", "/home/agent"), ("PATH", "/usr/bin")]);
    let mut env = ExecutionEnvPolicy::new(&outer).crew_agent_subprocess_env(&[], &[]);
    env.push((PLUGIN_BROKER_ENV.into(), socket.display().to_string()));
    env
}

/// `proc.spawn`'s child environment: the allowlist over the caller's.
fn proc_spawn_env(caller: &[(String, String)]) -> Vec<(String, String)> {
    let parent = EnvSnapshot::from_vars(caller.iter().map(|(key, value)| (key.as_str(), value)));
    ExecutionEnvPolicy::new(&parent).agent_subprocess_env(&[])
}

fn friction(fixture: &Fixture, env: &[(String, String)], entry_point: ToolEntryPoint) -> Value {
    let env = EnvSnapshot::from_vars(env.iter().map(|(key, value)| (key.as_str(), value)));
    let request = json!({"action": "add", "body": "validation failed", "during_task": TASK});
    let route = bridge_claimed_owner_call(
        &env,
        &fixture.global_root,
        ClaimedOwnerCall {
            binding: Some(&fixture.binding),
            process_machine_id: Some(FOLLOWER),
            name: "orbit.friction",
            input: &request,
            cwd: &fixture.worktree,
            workspace_root: &fixture.worktree,
            entry_point,
        },
    );
    match route {
        Some(ClaimedOwnerRoute::Forwarded(Ok(value))) => value,
        other => panic!("the friction must reach the owner: {other:?}"),
    }
}

fn recorded(fixture: &Fixture) -> usize {
    let calls = fixture.owner.calls.lock().unwrap();
    calls
        .iter()
        .filter(|(name, input, _)| {
            name == FRICTION && input["during_task"] == TASK && input["body"] == "validation failed"
        })
        .count()
}

#[test]
fn recovery_friction_reaches_the_owner_from_every_launch_path() {
    let fixture = Fixture::new();
    mask(&fixture);
    let broker = fixture.serve("step_failure_recovery");
    // Without an agent sandbox the engine starts no broker; the launch defers.
    let Some(provider) = engine_provider_env(
        "recovery_friction_reaches_the_owner_from_every_launch_path",
        Some(broker.socket_path()),
    ) else {
        return;
    };
    assert!(
        provider.iter().any(
            |(key, value)| key == PLUGIN_BROKER_ENV && Path::new(value) == broker.socket_path()
        ),
        "the engine's launch hands the provider this run's broker, not the outer one"
    );
    // The control: a launch whose broker did not bind hands the provider no
    // locator, so the capture above is what carries it, not the environment.
    let unbound = engine_provider_env("recovery_friction_unbound_control", None)
        .expect("the sandbox that hosted the first launch hosts this one");
    assert!(
        unbound.iter().all(|(key, _)| key != PLUGIN_BROKER_ENV),
        "an unbound broker leaves the provider without {PLUGIN_BROKER_ENV}: {unbound:?}"
    );
    let codex_mcp: Vec<(String, String)> = provider
        .iter()
        .filter(|(key, _)| MCP_MANAGED_BINDING_ENV_VARS.contains(&key.as_str()))
        .cloned()
        .collect();
    let spawned = proc_spawn_env(&provider);
    // A `proc.spawn` child that runs `orbit tool run`, which itself spawns.
    let respawned = proc_spawn_env(&spawned);

    let paths = [
        RecoveryLaunchPath {
            name: "provider shell",
            env: &provider,
            entry_point: ToolEntryPoint::Cli,
        },
        RecoveryLaunchPath {
            name: "orbit tool run from the shell",
            env: &provider,
            entry_point: ToolEntryPoint::Cli,
        },
        RecoveryLaunchPath {
            name: "provider MCP server",
            env: &provider,
            entry_point: ToolEntryPoint::Mcp,
        },
        RecoveryLaunchPath {
            name: "codex MCP server",
            env: &codex_mcp,
            entry_point: ToolEntryPoint::Mcp,
        },
        RecoveryLaunchPath {
            name: "proc.spawn",
            env: &spawned,
            entry_point: ToolEntryPoint::Cli,
        },
        RecoveryLaunchPath {
            name: "proc.spawn from a proc.spawn",
            env: &respawned,
            entry_point: ToolEntryPoint::Cli,
        },
    ];
    for (index, path) in paths.into_iter().enumerate() {
        friction(&fixture, path.env, path.entry_point);
        assert_eq!(recorded(&fixture), index + 1, "{}", path.name);
    }
}

/// A launch path that now carries the broker carries no wider authority: the
/// same refusals hold from the `proc.spawn` environment.
#[test]
fn the_launch_paths_widen_nothing_the_bridge_refuses() {
    let fixture = Fixture::new();
    mask(&fixture);
    let broker = fixture.serve("step_failure_recovery");
    let spawned = proc_spawn_env(&stand_in_env(broker.socket_path()));
    let env = EnvSnapshot::from_vars(spawned.iter().map(|(key, value)| (key.as_str(), value)));
    let call = |binding, machine, name: &str, input: &Value| {
        bridge_claimed_owner_call(
            &env,
            &fixture.global_root,
            ClaimedOwnerCall {
                binding,
                process_machine_id: machine,
                name,
                input,
                cwd: &fixture.worktree,
                workspace_root: &fixture.worktree,
                entry_point: ToolEntryPoint::Cli,
            },
        )
    };
    let refused = |route: Option<ClaimedOwnerRoute>, case: &str| match route {
        Some(ClaimedOwnerRoute::Forwarded(Err(error)))
        | Some(ClaimedOwnerRoute::Refused(error)) => error.to_string(),
        other => panic!("{case} must be refused: {other:?}"),
    };
    let binding = Some(&fixture.binding);
    for (case, input) in [
        (
            "friction during another task",
            json!({"body": "b", "during_task": "TSO-2"}),
        ),
        (
            "friction naming another task",
            json!({"body": "b", "task_id": "TSO-2"}),
        ),
        (
            "an underscore field",
            json!({"body": "b", "_worker_read": "tasks"}),
        ),
        (
            "another workspace",
            json!({"body": "b", "workspace": "hm_owner/ws_other"}),
        ),
    ] {
        refused(call(binding, Some(FOLLOWER), FRICTION, &input), case);
    }
    let error = refused(
        call(
            binding,
            Some(FOLLOWER),
            "orbit.task.update",
            &json!({"id": TASK}),
        ),
        "a tool outside the claimed-owner set",
    );
    assert!(error.contains("claimed_owner_bridge_refused"), "{error}");

    // A binding for another machine is not this process's claim: nothing
    // leaves for the broker.
    let foreign = WorkerInvocation {
        execution: orbit_types::task::ExecutionLocation {
            machine_id: "other-machine".into(),
            ..fixture.binding.execution.clone()
        },
        ..fixture.binding.clone()
    };
    let input = json!({"body": "b", "during_task": TASK});
    assert!(call(Some(&foreign), Some(FOLLOWER), FRICTION, &input).is_none());
    // A local, non-claimed session keeps its route.
    assert!(call(None, Some(FOLLOWER), FRICTION, &input).is_none());
    assert_eq!(recorded(&fixture), 0);
    assert!(fixture.owner.calls.lock().unwrap().is_empty());
}
