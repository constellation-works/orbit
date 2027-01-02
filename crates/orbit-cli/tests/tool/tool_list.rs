#![allow(missing_docs)]
// Tests use unwrap/expect to keep fixture setup readable.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use assert_cmd::cargo::cargo_bin_cmd;
use orbit_common::test_env;
use orbit_tools::ToolRegistry;
use orbit_types::tool::tool_family;
use predicates::prelude::*;
use regex::Regex;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use tempfile::tempdir;

use crate::git_repo;

const INACTIVE_TOOL_NAMES: &[&str] = &[
    // Candidate inspection remains on the CLI surface.
    "orbit.auto_task.show",
    "orbit.friction.show",
    "orbit.friction.tags",
    "orbit.task.locks",
    "orbit.task.locks.release",
    "orbit.task.locks.reserve",
];

/// An `orbit` invocation pinned to the fixture's own home, with no inherited
/// authority.
///
/// ORB-11300: clearing `ORBIT_ROOT` alone left the inherited
/// `ORBIT_REGISTRY_ROOT`/`ORBIT_WORKSPACE` pair in place, and that pair
/// outranks `HOME` — a suite launched from inside a managed Orbit run listed
/// and initialized against the live workspace instead of this temp one.
fn orbit_at_home(work: &std::path::Path, home: &std::path::Path) -> assert_cmd::Command {
    let mut command = cargo_bin_cmd!("orbit");
    test_env::clear_inherited_authority(|name| {
        command.env_remove(name);
    });
    command
        .current_dir(work)
        .env("HOME", home)
        .env("USERPROFILE", home);
    command
}

/// The same invocation as [`orbit_at_home`], claiming operator capability the
/// way the denial message asks for it. A test binary is not a terminal, so the
/// chokepoint would otherwise resolve it as an unidentified caller.
fn orbit_at_home_as_operator(
    work: &std::path::Path,
    home: &std::path::Path,
) -> assert_cmd::Command {
    let mut command = orbit_at_home(work, home);
    command.env("ORBIT_OPERATOR", "1");
    command
}

#[cfg(unix)]
#[test]
fn disabled_external_tool_remains_inspectable_without_becoming_executable() {
    use std::os::unix::fs::PermissionsExt;

    let temp = tempdir().unwrap();
    let home = temp.path().join("home");
    let work = temp.path().join("work");
    std::fs::create_dir_all(&home).unwrap();
    git_repo::seal_lookup_boundary(&work);
    let json = |args: &[&str]| -> Value {
        let stdout = orbit_at_home(&work, &home)
            .args(args)
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        serde_json::from_slice(&stdout).unwrap()
    };
    let marker = work.join("execution-marker");
    let executable = work.join("fixture-tool");
    let quoted_marker = marker.to_string_lossy().replace('\'', "'\"'\"'");
    std::fs::write(
        &executable,
        format!("#!/bin/sh\nprintf executed > '{quoted_marker}'\nprintf '{{\"ok\":true}}\\n'\n"),
    )
    .unwrap();
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
    let name = "qa.disabled_inspection";
    json(&[
        "tool",
        "add",
        executable.to_str().unwrap(),
        "--name",
        name,
        "--description",
        "isolated fixture",
        "--format",
        "json",
    ]);
    let enabled = json(&["tool", "show", name, "--format", "json"]);
    json(&["tool", "disable", name, "--format", "json"]);
    let disabled = json(&["tool", "show", name, "--format", "json"]);
    assert_eq!(disabled["name"], name);
    assert_eq!(disabled["enabled"], false);
    assert_eq!(disabled["active"], true);
    assert_eq!(disabled["status"], "disabled");
    assert_eq!(disabled["description"], enabled["description"]);
    assert_eq!(disabled["parameters"], enabled["parameters"]);
    let listed = json(&["tool", "list", "--all", "--json"]);
    assert!(
        listed
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row == &disabled)
    );
    orbit_at_home(&work, &home)
        .args(["tool", "run", name, "--input", "{}", "--format", "json"])
        .assert()
        .failure();
    assert!(
        !marker.exists(),
        "inspection must not re-enable or execute a disabled external tool"
    );
    assert_eq!(json(&["tool", "show", name, "--format", "json"]), disabled);
    let held_executable = work.join("held-fixture-tool");
    std::fs::rename(&executable, &held_executable).unwrap();
    assert_eq!(
        json(&["tool", "show", name, "--format", "json"]),
        disabled,
        "missing executable must not erase catalog metadata"
    );
    std::fs::rename(&held_executable, &executable).unwrap();
    let builtin = json(&["tool", "show", "orbit.task.list", "--format", "json"]);
    orbit_at_home(&work, &home)
        .args([
            "tool",
            "add",
            executable.to_str().unwrap(),
            "--name",
            "orbit.task.list",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("cannot overwrite built-in"));
    assert_eq!(
        json(&["tool", "show", "orbit.task.list", "--format", "json"]),
        builtin
    );
    orbit_at_home(&work, &home)
        .args(["tool", "show", "qa.no_such_tool", "--format", "json"])
        .assert()
        .failure();
    json(&["tool", "enable", name, "--format", "json"]);
    assert_eq!(
        json(&["tool", "run", name, "--input", "{}", "--format", "json"])["ok"],
        true
    );
    assert!(
        marker.exists(),
        "the fixture must establish that an enabled call really executes"
    );
}

#[test]
fn tool_list_json_hides_inactive_tools_by_default() {
    let temp = tempdir().expect("tempdir");
    let home = temp.path().join("home");
    let work = temp.path().join("work");
    std::fs::create_dir_all(&home).expect("create home");
    git_repo::seal_lookup_boundary(&work);

    let output = orbit_at_home(&work, &home)
        .args(["tool", "list", "--json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let tools: Vec<serde_json::Value> = serde_json::from_slice(&output).expect("tool list JSON");
    let names = tools
        .iter()
        .map(|tool| tool["name"].as_str().expect("tool name").to_string())
        .collect::<BTreeSet<_>>();

    for inactive in INACTIVE_TOOL_NAMES {
        assert!(
            !names.contains(*inactive),
            "inactive tool must not be visible through default `orbit tool list`: {inactive}"
        );
    }

    let task_show = tools
        .iter()
        .find(|tool| tool["name"] == "orbit.task.show")
        .expect("task show tool");
    let parameters = task_show["parameters"]
        .as_array()
        .expect("parameters array");
    assert!(
        parameters
            .iter()
            .all(|param| { !matches!(param["name"].as_str(), Some("with_context" | "max_docs")) })
    );
    assert!(parameters.iter().any(|param| {
        param["name"] == "workspace"
            && param["param_type"] == "string"
            && param["required"] == false
            && param["description"]
                .as_str()
                .is_some_and(|description| description.contains("resolved globally by default"))
    }));
}

#[test]
fn abandon_tool_description_scopes_effect_to_selected_experiment() {
    let temp = tempdir().expect("tempdir");
    let home = temp.path().join("home");
    let work = temp.path().join("work");
    std::fs::create_dir_all(&home).expect("create home");
    git_repo::seal_lookup_boundary(&work);

    let json = orbit_at_home(&work, &home)
        .args(["tool", "list", "--json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let tools: Vec<Value> = serde_json::from_slice(&json).expect("tool list JSON");
    let abandon = tools
        .iter()
        .find(|tool| tool["name"] == "orbit.experiment.abandon")
        .expect("abandon tool");
    let description = abandon["description"]
        .as_str()
        .expect("abandon description");

    assert!(
        description.contains("Fresh admissions get no overlay from this experiment;"),
        "fresh-admission scope must stay experiment-specific: {description}"
    );
    assert!(
        description.contains("other running experiments can still apply their overlays."),
        "other running experiments must retain their overlays: {description}"
    );
    assert!(
        description.chars().count() <= 300,
        "abandon description exceeds the 300-character budget: {description}"
    );

    let plain = orbit_at_home(&work, &home)
        .args(["tool", "list"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let plain = String::from_utf8_lossy(&plain);
    assert!(
        plain.contains(description),
        "plain and JSON tool lists should expose the same abandon description: {plain}"
    );
}

#[test]
fn retired_docs_tools_are_absent_and_unknown_to_tool_run() {
    let temp = tempdir().expect("tempdir");
    let home = temp.path().join("home");
    let work = temp.path().join("work");
    std::fs::create_dir_all(&home).expect("create home");
    git_repo::seal_lookup_boundary(&work);

    let output = orbit_at_home(&work, &home)
        .args(["tool", "list", "--json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let tools: Vec<serde_json::Value> = serde_json::from_slice(&output).expect("tool list JSON");
    assert!(
        tools.iter().all(|tool| {
            !tool["name"]
                .as_str()
                .is_some_and(|name| name.starts_with("orbit.docs."))
        }),
        "retired orbit.docs tools must not be listed"
    );

    orbit_at_home(&work, &home)
        .args(["tool", "run", "orbit.docs.list", "--input", "{}"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("tool not found: orbit.docs.list"));
}

#[test]
fn tool_list_json_all_includes_inactive_tools_with_status() {
    let temp = tempdir().expect("tempdir");
    let home = temp.path().join("home");
    let work = temp.path().join("work");
    std::fs::create_dir_all(&home).expect("create home");
    git_repo::seal_lookup_boundary(&work);

    let output = orbit_at_home(&work, &home)
        .args(["tool", "list", "--json", "--all"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let tools: Vec<serde_json::Value> = serde_json::from_slice(&output).expect("tool list JSON");

    for inactive in INACTIVE_TOOL_NAMES {
        let tool = tools
            .iter()
            .find(|tool| tool["name"] == *inactive)
            .unwrap_or_else(|| panic!("inactive tool missing from --all: {inactive}"));
        assert_eq!(tool["status"], "inactive");
        assert_eq!(tool["active"], false);
    }

    let mint = tools
        .iter()
        .find(|tool| tool["name"] == "orbit.auto_task")
        .expect("auto-task tool, whose actions include mint");
    assert_eq!(mint["status"], "active");
    let friction = tools
        .iter()
        .find(|tool| tool["name"] == "orbit.friction")
        .expect("friction tool");
    assert_eq!(friction["status"], "active");
    assert!(
        !tools
            .iter()
            .any(|tool| tool["name"] == "orbit.friction.stats")
    );
    let reserve = tools
        .iter()
        .find(|tool| tool["name"] == "orbit.task.locks.reserve")
        .expect("reserve tool");
    let description = reserve["description"]
        .as_str()
        .expect("reserve description");
    assert!(
        description.contains("Exactly one of `task_ids` or `files`"),
        "{description}"
    );
    let parameters = reserve["parameters"].as_array().expect("parameters array");
    assert!(parameters.iter().any(|param| {
        param["name"] == "task_ids"
            && param["param_type"] == "string_list"
            && param["required"] == false
    }));
    assert!(parameters.iter().any(|param| {
        param["name"] == "files"
            && param["param_type"] == "string_list"
            && param["required"] == false
    }));
}

/// Regression (ORB-21414): array parameters of structured entries advertise
/// object items, not a bare array an agent can fill with strings.
#[test]
fn structured_array_parameters_advertise_object_items() {
    let temp = tempdir().expect("tempdir");
    let home = temp.path().join("home");
    let work = temp.path().join("work");
    std::fs::create_dir_all(&home).expect("create home");
    git_repo::seal_lookup_boundary(&work);
    let output = orbit_at_home(&work, &home)
        .args(["tool", "list", "--json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let tools: Vec<Value> = serde_json::from_slice(&output).expect("tool list JSON");
    for (tool, param) in [
        ("orbit.decision", "options"),
        ("orbit.task.block_triage", "options"),
    ] {
        let tool_json = tools
            .iter()
            .find(|candidate| candidate["name"] == tool)
            .unwrap_or_else(|| panic!("{tool} is listed"));
        let parameter = tool_json["parameters"]
            .as_array()
            .expect("parameters array")
            .iter()
            .find(|candidate| candidate["name"] == param)
            .unwrap_or_else(|| panic!("{tool} has {param}"));
        assert_eq!(parameter["param_type"], "object_array", "{tool} {param}");
    }
}

#[test]
fn tool_show_displays_lock_reservation_shapes() {
    let temp = tempdir().expect("tempdir");
    let home = temp.path().join("home");
    let work = temp.path().join("work");
    std::fs::create_dir_all(&home).expect("create home");
    git_repo::seal_lookup_boundary(&work);

    orbit_at_home(&work, &home)
        .args(["tool", "show", "orbit.task.locks.reserve"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Status:"))
        .stdout(predicate::str::contains("inactive"))
        .stdout(predicate::str::contains("task_ids"))
        .stdout(predicate::str::contains("files"))
        .stdout(predicate::str::contains("optional"))
        .stdout(predicate::str::contains(
            "Exactly one of `task_ids` or `files`",
        ));
}

#[test]
fn tool_run_rejects_inactive_tools() {
    let temp = tempdir().expect("tempdir");
    let home = temp.path().join("home");
    let work = temp.path().join("work");
    std::fs::create_dir_all(&home).expect("create home");
    git_repo::init(&work);

    orbit_at_home(&work, &home)
        .args(["workspace", "init", "--name", "inactive-audit"])
        .assert()
        .success();
    // Exercise both registry refusal sites through their real CLI callers.
    let refused = orbit_at_home(&work, &home)
        .args([
            "tool",
            "run",
            "orbit.friction.list",
            "--input",
            "{\"model\":\"codex\"}",
        ])
        .assert()
        .failure()
        .stdout(predicate::str::is_empty())
        .stderr(predicate::str::contains("policy denied"))
        .get_output()
        .stderr
        .clone();
    let refusal = String::from_utf8_lossy(&refused);
    assert!(
        refusal.contains("orbit.search"),
        "the refusal must name the supported agent listing:\n{refusal}"
    );
    assert!(
        !refusal.contains("operator"),
        "the refusal must not offer a capability override:\n{refusal}"
    );
    // The single-record route names the same agent search with the friction ID
    // as the query; the tool itself stays inactive.
    let refused_show = orbit_at_home(&work, &home)
        .args([
            "tool",
            "run",
            "orbit.friction.show",
            "--input",
            "{\"id\":\"F2026-01-001\",\"model\":\"codex\"}",
        ])
        .assert()
        .failure()
        .stdout(predicate::str::is_empty())
        .stderr(predicate::str::contains("policy denied"))
        .get_output()
        .stderr
        .clone();
    let refusal_show = String::from_utf8_lossy(&refused_show);
    assert!(
        refusal_show.contains("orbit.search"),
        "the show refusal must name the supported agent search:\n{refusal_show}"
    );
    assert!(
        refusal_show.contains("kind") && refusal_show.contains("friction"),
        "the show refusal must name the friction search kind:\n{refusal_show}"
    );
    assert!(
        refusal_show.contains("friction ID"),
        "the show refusal must say the query selects one record:\n{refusal_show}"
    );
    assert!(
        !refusal_show.contains("operator"),
        "the show refusal must not offer a capability override:\n{refusal_show}"
    );
    orbit_at_home(&work, &home)
        .args(["tool", "enable", "orbit.friction.list"])
        .assert()
        .failure()
        .stdout(predicate::str::is_empty())
        .stderr(predicate::str::contains("policy denied"));
    let output = orbit_at_home(&work, &home)
        .args(["audit", "list", "--json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let events: Value = serde_json::from_slice(&output).unwrap();
    for (subcommand, expected) in [("run", 2), ("enable", 1)] {
        let attempts: Vec<_> = events
            .as_array()
            .unwrap()
            .iter()
            .filter(|event| event["command"] == "tool" && event["subcommand"] == subcommand)
            .collect();
        assert_eq!(
            attempts.len(),
            expected,
            "{expected} rows for inactive {subcommand} refusals (list and show)"
        );
        for attempt in &attempts {
            assert_eq!(
                attempt["status"], "denied",
                "inactive {subcommand} is a policy denial"
            );
        }
    }

    // The listing the refusal names answers the same agent: a friction filed
    // here comes back from `orbit.search` with no query.
    let filed = orbit_at_home(&work, &home)
        .args([
            "tool",
            "run",
            "orbit.friction",
            "--input",
            "{\"action\":\"add\",\"title\":\"Inactive listing probe\",\"body\":\"Filed to check the listing the refusal names.\",\"model\":\"codex\"}",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let filed: Value = serde_json::from_slice(&filed).unwrap();
    let listed = orbit_at_home(&work, &home)
        .args([
            "tool",
            "run",
            "orbit.search",
            "--input",
            "{\"kind\":\"friction\",\"model\":\"codex\"}",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let listing: Value = serde_json::from_slice(&listed).unwrap();
    assert!(
        listing["results"]
            .as_array()
            .unwrap()
            .iter()
            .any(|hit| hit["id"] == filed["id"]),
        "the search the refusal names must list the friction just filed:\n{listing}"
    );

    // The single-record route the show refusal names answers the same agent:
    // a query carrying the filed friction ID selects that record.
    let filed_id = filed["id"].as_str().expect("filed friction id");
    let singled = orbit_at_home(&work, &home)
        .args([
            "tool",
            "run",
            "orbit.search",
            "--input",
            &format!("{{\"kind\":\"friction\",\"query\":\"{filed_id}\",\"model\":\"codex\"}}"),
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let singled: Value = serde_json::from_slice(&singled).unwrap();
    assert!(
        singled["results"]
            .as_array()
            .unwrap()
            .iter()
            .any(|hit| hit["id"] == filed["id"]),
        "the search the show refusal names must select the filed friction by ID:\n{singled}"
    );
}

/// [ORB-12581] `orbit.drain.claims` is off the MCP surface and has no
/// subcommand of its own, so `orbit tool run` is the operator's only route to
/// it — the one both copies of the shipped `tool-surface-*.md` references name. Registering
/// it inactive made that command fail on every surface, with a refusal that
/// no capability could clear.
#[test]
fn tool_run_reaches_the_operator_claim_listing() {
    let temp = tempdir().expect("tempdir");
    let home = temp.path().join("home");
    let work = temp.path().join("work");
    std::fs::create_dir_all(&home).expect("create home");
    git_repo::init(&work);

    orbit_at_home(&work, &home)
        .args(["workspace", "init", "--name", "drain-claims-test"])
        .assert()
        .success();

    const CLAIMS: &[&str] = &["tool", "run", "orbit.drain.claims", "--input", "{}"];

    // Unidentified callers are refused by the governed-operation registry —
    // not by the agent-surface gate, which would be unclearable.
    let refused = orbit_at_home(&work, &home)
        .args(CLAIMS)
        .assert()
        .failure()
        .get_output()
        .stderr
        .clone();
    let refusal = String::from_utf8_lossy(&refused);
    assert!(refusal.contains("capability denied"), "{refusal}");
    assert!(refusal.contains("operator"), "{refusal}");
    assert!(
        !refusal.contains("inactive on the agent tool surface"),
        "the operator route must not be closed by placement:\n{refusal}"
    );

    let listed = orbit_at_home_as_operator(&work, &home)
        .args(CLAIMS)
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let claims: serde_json::Value = serde_json::from_slice(&listed).expect("claim listing JSON");
    assert!(
        claims.as_array().is_some_and(|claims| claims.is_empty()),
        "a fresh workspace holds no execution claims: {claims}"
    );
}

#[cfg(unix)]
#[test]
fn operator_can_run_the_claim_inspection_command_from_attention() {
    let temp = tempdir().expect("tempdir");
    let home = temp.path().join("home");
    let work = temp.path().join("work");
    std::fs::create_dir_all(&home).expect("create home");
    git_repo::init(&work);
    orbit_at_home(&work, &home)
        .args([
            "init",
            "--non-interactive",
            "--skip-host-prerequisites",
            "--machine-name",
            "stale-claim-host",
            "--task-prefix",
            "SCL",
        ])
        .assert()
        .success();
    orbit_at_home(&work, &home)
        .args(["workspace", "init", "--name", "stale-claim-test"])
        .assert()
        .success();
    let read = |args: &[&str]| -> Value {
        let mut command = orbit_at_home_as_operator(&work, &home);
        let output = command.args(args).assert().success();
        serde_json::from_slice(&output.get_output().stdout).expect("CLI JSON")
    };
    let workspace = read(&["workspace", "show", "--json"]);
    let workspace_id = workspace["workspace"]["id"].as_str().unwrap();
    let task = read(&[
        "task",
        "add",
        "--title",
        "Expired claim",
        "--complexity",
        "low",
        "--json",
    ]);
    let task_id = task["id"].as_str().unwrap();

    // One expired reservation makes the inspection step deterministic.
    let expired_at = "2020-01-01T00:00:00Z";
    let claim = json!({
        "claim_id": "claim-expired",
        "task_id": task_id,
        "request_id": "request-expired",
        "executed_on": {"machine_id": "other-host"},
        "run_context": {"run_id": "parent-fixture", "job_name": "fixture"},
        "footprint": [],
        "reservation_id": "reservation-expired",
        "reservation_expires_at": expired_at,
        "phase": "claimed",
    });
    rusqlite::Connection::open(home.join(".orbit/orbit.db"))
        .unwrap()
        .execute(
            "INSERT INTO task_coordination_rows
             (workspace_id, kind, row_id, payload_json, journal_id, created_at)
             VALUES (?1, 'distributed-execution-claim-v1', 'claim-expired', ?2, 'fixture', ?3)",
            rusqlite::params![workspace_id, claim.to_string(), expired_at],
        )
        .unwrap();

    let attention = read(&["attention", "--kind", "claim_stale", "--json"]);
    let step = &attention["items"][0]["next"]["also"][0];
    assert_eq!(step["tool"], "orbit.drain.claims", "{attention}");
    let command = step["command"].as_str().unwrap();

    // A fresh noninteractive shell inherits fixture routing but no grant.
    let binary_dir = Path::new(env!("CARGO_BIN_EXE_orbit")).parent().unwrap();
    let path = std::env::var_os("PATH").unwrap_or_default();
    let path = std::env::join_paths(
        std::iter::once(binary_dir.to_path_buf()).chain(std::env::split_paths(&path)),
    )
    .unwrap();
    let output = assert_cmd::Command::new("sh")
        .env_clear()
        .env("PATH", path)
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .current_dir(&work)
        .args(["-c", command])
        .assert()
        .success();
    let claims: Value = serde_json::from_slice(&output.get_output().stdout).unwrap();
    assert_eq!(claims.as_array().unwrap().len(), 1, "{claims}");
    assert_eq!(claims[0]["claim"]["task_id"], task_id, "{claims}");
}

/// [ORB-12582] The owner's read-only drain surface answers `orbit tool run` on
/// the owner's own machine.
///
/// `orbit tool list` advertises both tools as active, and the CLI expresses a
/// caller's authority in the process envelope rather than in the session it
/// builds — `local_tool_session_context` carries machine identity, transport,
/// and a trace ID, and no capabilities at all. A capability read inside the
/// application function therefore refused every `orbit tool run` call while the
/// same tools answered over MCP. The floor is now a governed row, so this test
/// spawns the real binary: a session synthesized in a unit test cannot stand in
/// for the one the CLI actually sends.
#[test]
fn tool_run_serves_the_owner_local_read_only_drain_surface() {
    let temp = tempdir().expect("tempdir");
    let home = temp.path().join("home");
    let work = temp.path().join("work");
    std::fs::create_dir_all(&home).expect("create home");
    git_repo::init(&work);

    orbit_at_home(&work, &home)
        .args(["workspace", "init", "--name", "drain-read-only-test"])
        .assert()
        .success();

    const PROBE: &[&str] = &["tool", "run", "orbit.drain.probe", "--input", "{}"];
    const LOOKUP: &[&str] = &[
        "tool",
        "run",
        "orbit.drain.receipt.lookup",
        "--input",
        r#"{"request_id":"req-never-sent"}"#,
    ];

    // Both tools are advertised as active, so the surface has to serve them.
    let listed = orbit_at_home(&work, &home)
        .args(["tool", "list", "--json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let tools: Vec<serde_json::Value> = serde_json::from_slice(&listed).expect("tool list JSON");
    for name in ["orbit.drain.probe", "orbit.drain.receipt.lookup"] {
        let tool = tools
            .iter()
            .find(|tool| tool["name"] == name)
            .unwrap_or_else(|| panic!("{name} missing from `orbit tool list`"));
        assert_eq!(tool["status"], "active", "{name}");
    }

    let probed = orbit_at_home_as_operator(&work, &home)
        .args(PROBE)
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let report: serde_json::Value = serde_json::from_slice(&probed).expect("probe JSON");
    assert_eq!(report["creates_admission_state"], false);
    assert_eq!(report["session"]["remote"], false, "{report}");
    // The reported set is the one the chokepoint resolved, not the empty set
    // the CLI's session envelope carries.
    assert!(
        report["session"]["capabilities"]
            .as_array()
            .expect("capabilities")
            .iter()
            .any(|capability| capability == "operator"),
        "{report}"
    );

    let looked_up = orbit_at_home_as_operator(&work, &home)
        .args(LOOKUP)
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let lookup: serde_json::Value = serde_json::from_slice(&looked_up).expect("lookup JSON");
    assert_eq!(lookup["outcome"], "not_found", "{lookup}");
    assert_eq!(lookup["grants_execution_authority"], false);

    // A follower holds `agent` and nothing more, and that is who the surface
    // exists for: the floor admits it on the CLI as it does over MCP.
    let as_agent = orbit_at_home(&work, &home)
        .env("ORBIT_AGENT_MODEL", "codex")
        .args(PROBE)
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let agent_report: serde_json::Value = serde_json::from_slice(&as_agent).expect("agent probe");
    assert_eq!(agent_report["session"]["capabilities"], json!(["agent"]));

    // A caller the chokepoint cannot identify still gets no answer about the
    // owner's workspace, and hears which capability it needed.
    let refused = orbit_at_home(&work, &home)
        .args(PROBE)
        .assert()
        .failure()
        .get_output()
        .stderr
        .clone();
    let refusal = String::from_utf8_lossy(&refused);
    assert!(refusal.contains("capability denied"), "{refusal}");
    assert!(refusal.contains("agent"), "{refusal}");
}

/// [ORB-21263] Every tool `orbit tool list` reports belongs to exactly one
/// MCP toolset, inactive ones included, so every role can be stated in
/// toolsets. A builtin MCP tool missing from the toolset table reports none.
#[test]
fn every_listed_tool_belongs_to_one_mcp_toolset() {
    let temp = tempdir().expect("tempdir");
    let home = temp.path().join("home");
    let work = temp.path().join("work");
    std::fs::create_dir_all(&home).expect("create home");
    git_repo::seal_lookup_boundary(&work);

    let output = orbit_at_home(&work, &home)
        .args(["tool", "list", "--json", "--all"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let tools: Vec<serde_json::Value> = serde_json::from_slice(&output).expect("tool list JSON");
    assert!(!tools.is_empty());
    let unplaced = tools
        .iter()
        .filter(|tool| {
            tool["mcp_toolset"]
                .as_str()
                .is_none_or(|toolset| toolset.parse::<orbit_types::tool::McpToolset>().is_err())
        })
        .map(|tool| tool["name"].to_string())
        .collect::<Vec<_>>();
    assert!(unplaced.is_empty(), "tools without a toolset: {unplaced:?}");
    // The always-on core is discovery only; no registry tool joins it.
    let core = tools
        .iter()
        .filter(|tool| tool["mcp_toolset"] == "core")
        .map(|tool| tool["name"].to_string())
        .collect::<Vec<_>>();
    assert!(
        core.is_empty(),
        "registry tools in the always-on core: {core:?}"
    );
}

#[test]
fn tool_show_reflects_registry_enums_and_handlers_refuse_unknown_values() {
    let temp = tempdir().expect("tempdir");
    let home = temp.path().join("home");
    let work = temp.path().join("work");
    std::fs::create_dir_all(&home).expect("create home");
    git_repo::init(&work);
    orbit_at_home(&work, &home)
        .args([
            "init",
            "--non-interactive",
            "--skip-host-prerequisites",
            "--machine-name",
            "tool-show-enums",
            "--task-prefix",
            "TSE",
        ])
        .assert()
        .success();
    orbit_at_home(&work, &home)
        .args(["workspace", "init", "--name", "tool-show-enums"])
        .assert()
        .success();

    let show_json = |args: &[&str]| -> Value {
        let stdout = orbit_at_home(&work, &home)
            .args(args)
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        serde_json::from_slice(&stdout).expect("valid tool show JSON")
    };

    for (tool, expected_params) in [
        (
            "orbit.task.add",
            &[
                ("priority", &["low", "medium", "high", "critical"][..]),
                ("complexity", &["low", "medium", "hard", "xhard"][..]),
                ("type", &["feature", "bug", "refactor", "chore"][..]),
                (
                    "origin",
                    &["operator_request", "orchestrator_initiative", "automation"][..],
                ),
            ][..],
        ),
        (
            "orbit.task.update",
            &[
                ("priority", &["low", "medium", "high", "critical"][..]),
                ("complexity", &["low", "medium", "hard", "xhard"][..]),
                ("type", &["feature", "bug", "refactor", "chore"][..]),
                (
                    "origin",
                    &["operator_request", "orchestrator_initiative", "automation"][..],
                ),
            ][..],
        ),
        (
            "orbit.task.list",
            &[
                (
                    "status",
                    &[
                        "proposed",
                        "backlog",
                        "in-progress",
                        "review",
                        "done",
                        "blocked",
                        "archived",
                        "rejected",
                        "someday",
                    ][..],
                ),
                ("type", &["feature", "bug", "refactor", "chore"][..]),
                ("priority", &["low", "medium", "high", "critical"][..]),
                ("runs_on", &["linux", "macos", "windows"][..]),
            ][..],
        ),
    ] {
        let doc = show_json(&["tool", "show", tool, "--json"]);
        let params = doc["parameters"].as_array().expect("parameters array");
        for (name, expected) in expected_params {
            let param = params
                .iter()
                .find(|entry| entry["name"] == *name)
                .unwrap_or_else(|| panic!("{tool} missing parameter {name}"));
            let values: Vec<&str> = param["enum"]
                .as_array()
                .unwrap_or_else(|| panic!("{tool}.{name} missing enum in tool show --json"))
                .iter()
                .filter_map(Value::as_str)
                .collect();
            assert_eq!(values, *expected, "{tool}.{name} tool show enum mismatch");
        }
    }

    let detail_json = show_json(&[
        "tool",
        "show",
        "orbit.task.add",
        "--parameter",
        "complexity",
        "--json",
    ]);
    assert_eq!(
        detail_json["enum"],
        json!(["low", "medium", "hard", "xhard"])
    );
    let detail_plain = orbit_at_home(&work, &home)
        .args([
            "tool",
            "show",
            "orbit.task.add",
            "--parameter",
            "complexity",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let detail_plain = String::from_utf8_lossy(&detail_plain);
    assert!(
        detail_plain.contains("Allowed values: low, medium, hard, xhard"),
        "plain --parameter detail should show allowed values: {detail_plain}"
    );

    let list_plain = orbit_at_home(&work, &home)
        .args(["tool", "show", "orbit.task.list"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let list_plain = String::from_utf8_lossy(&list_plain);
    assert!(
        list_plain.contains("feature, bug, refactor, chore"),
        "plain tool show table should display enum values: {list_plain}"
    );

    for (tool, input, expected_fragment) in [
        (
            "orbit.task.list",
            r#"{"status":["bogus"]}"#,
            "valid statuses:",
        ),
        (
            "orbit.task.list",
            r#"{"type":"bogus"}"#,
            "valid types: feature, bug, refactor, chore",
        ),
        (
            "orbit.task.list",
            r#"{"priority":"bogus"}"#,
            "valid priorities: low, medium, high, critical",
        ),
        (
            "orbit.task.add",
            r#"{"title":"x","description":"y","complexity":"bogus"}"#,
            "valid complexities: low, medium, hard, xhard",
        ),
    ] {
        let stderr = orbit_at_home(&work, &home)
            .args(["tool", "run", tool, "--input", input])
            .assert()
            .failure()
            .get_output()
            .stderr
            .clone();
        let stderr = String::from_utf8_lossy(&stderr);
        assert!(
            stderr.contains(expected_fragment),
            "{tool} {input} refusal should include `{expected_fragment}`: {stderr}"
        );
    }
}

#[test]
fn tool_list_json_bounds_builtin_description_length() {
    const MAX_BUILTIN_TOOL_DESCRIPTION_CHARS: usize = 300;
    let temp = tempdir().expect("tempdir");
    let home = temp.path().join("home");
    let work = temp.path().join("work");
    std::fs::create_dir_all(&home).expect("create home");
    git_repo::seal_lookup_boundary(&work);

    for args in [
        &["tool", "list", "--json"][..],
        &["tool", "list", "--all", "--json"][..],
    ] {
        let output = orbit_at_home(&work, &home)
            .args(args)
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        let tools: Vec<Value> = serde_json::from_slice(&output).expect("tool list JSON");
        assert!(!tools.is_empty());
        let mut over = Vec::new();
        for tool in &tools {
            if tool["builtin"] == false {
                continue;
            }
            let name = tool["name"].as_str().expect("tool name");
            let description = tool["description"].as_str().expect("tool description");
            let len = description.chars().count();
            if len > MAX_BUILTIN_TOOL_DESCRIPTION_CHARS {
                over.push(format!("{len:>4} chars: {name}"));
            }
        }
        assert!(
            over.is_empty(),
            "`orbit {}` builtin descriptions exceed {MAX_BUILTIN_TOOL_DESCRIPTION_CHARS} chars:\n{}",
            args.join(" "),
            over.join("\n")
        );
    }
}

fn orbit_skill_references_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../orbit-core/assets/skills/orbit/references")
}

fn collect_builtin_tool_and_action_schemas() -> Vec<orbit_types::tool::ToolSchema> {
    let mut registry = ToolRegistry::new();
    registry.register_builtins();

    let mut seen = BTreeSet::new();
    let mut schemas = Vec::new();
    for schema in registry.all_schemas() {
        if !schema.builtin {
            continue;
        }
        if let Some(family) = tool_family(&schema.name) {
            for action in family.actions {
                if let Some(action_schema) = registry.get_schema(action.operation)
                    && seen.insert(action_schema.name.clone())
                {
                    schemas.push(action_schema);
                }
            }
        }
        if seen.insert(schema.name.clone()) {
            schemas.push(schema);
        }
    }
    schemas.sort_by(|left, right| left.name.cmp(&right.name));
    schemas
}

fn markdown_has_heading(markdown: &str, heading: &str, numbered_prefix: &Regex) -> bool {
    markdown.lines().any(|line| {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix('#') else {
            return false;
        };
        let raw_heading = rest.trim_start_matches('#').trim();
        raw_heading == heading || numbered_prefix.replace(raw_heading, "") == heading
    })
}

fn markdown_has_table_row(markdown: &str, row_key: &str) -> bool {
    markdown.lines().any(|line| {
        let trimmed = line.trim();
        if !trimmed.starts_with('|') {
            return false;
        }
        let mut cells = trimmed.split('|');
        let _leading = cells.next();
        cells
            .next()
            .is_some_and(|first_cell| first_cell.trim() == row_key)
    })
}

fn glob_matches_reference(references_dir: &Path, pattern: &str) -> bool {
    let Some((prefix, suffix)) = pattern.split_once('*') else {
        return false;
    };
    let Ok(entries) = std::fs::read_dir(references_dir) else {
        return false;
    };
    entries.filter_map(Result::ok).any(|entry| {
        let file_name = entry.file_name();
        let name = file_name.to_string_lossy();
        name.starts_with(prefix) && name.ends_with(suffix) && entry.path().is_file()
    })
}

#[test]
fn builtin_tool_descriptions_cite_existing_skill_references_and_sections() {
    let references_dir = orbit_skill_references_dir();
    assert!(
        references_dir.is_dir(),
        "missing orbit skill references directory: {}",
        references_dir.display()
    );

    let file_re =
        Regex::new(r"(?:references/)?([A-Za-z0-9_*/-]+\.md)").expect("valid reference file regex");
    let section_re = Regex::new(concat!(
        r"(?:,\s*section\s+`([^`]+)`",
        r"|\s+under\s+([A-Z][A-Za-z0-9 -]+)\.",
        r"|reference,\s+([A-Z][A-Za-z0-9 -]+),)",
    ))
    .expect("valid section regex");
    let row_re = Regex::new(r",\s*row\s+`([^`]+)`").expect("valid row regex");
    let numbered_prefix = Regex::new(r"^\d+\.\s+").expect("valid heading prefix regex");

    let schemas = collect_builtin_tool_and_action_schemas();
    assert!(!schemas.is_empty(), "expected built-in tool schemas");

    let mut broken = Vec::new();
    for schema in &schemas {
        let mut cited_files = Vec::new();
        for caps in file_re.captures_iter(&schema.description) {
            let full = caps.get(0).expect("full match");
            let rel_path = caps.get(1).expect("rel path").as_str();
            cited_files.push((full.start(), rel_path));
            if rel_path.contains('*') {
                if !glob_matches_reference(&references_dir, rel_path) {
                    broken.push(format!(
                        "{}: glob `references/{rel_path}` matches no file in {}",
                        schema.name,
                        references_dir.display()
                    ));
                }
            } else if !references_dir.join(rel_path).is_file() {
                broken.push(format!(
                    "{}: cited reference `{rel_path}` does not exist under {}",
                    schema.name,
                    references_dir.display()
                ));
            }
        }

        let target_file_for_offset = |offset: usize| -> Option<&str> {
            cited_files
                .iter()
                .rev()
                .find(|(pos, _)| *pos <= offset)
                .map(|(_, path)| *path)
        };

        for caps in section_re.captures_iter(&schema.description) {
            let offset = caps.get(0).expect("section match").start();
            let section = caps
                .get(1)
                .or_else(|| caps.get(2))
                .or_else(|| caps.get(3))
                .expect("section name")
                .as_str();
            let Some(rel_path) = target_file_for_offset(offset) else {
                broken.push(format!(
                    "{}: section `{section}` cited without a preceding reference file",
                    schema.name
                ));
                continue;
            };
            let path = references_dir.join(rel_path);
            let Ok(markdown) = std::fs::read_to_string(&path) else {
                continue;
            };
            if !markdown_has_heading(&markdown, section, &numbered_prefix) {
                broken.push(format!(
                    "{}: section `{section}` not found in `{rel_path}`",
                    schema.name
                ));
            }
        }

        for caps in row_re.captures_iter(&schema.description) {
            let offset = caps.get(0).expect("row match").start();
            let row = caps.get(1).expect("row name").as_str();
            let Some(rel_path) = target_file_for_offset(offset) else {
                broken.push(format!(
                    "{}: row `{row}` cited without a preceding reference file",
                    schema.name
                ));
                continue;
            };
            let path = references_dir.join(rel_path);
            let Ok(markdown) = std::fs::read_to_string(&path) else {
                continue;
            };
            if !markdown_has_table_row(&markdown, row) {
                broken.push(format!(
                    "{}: table row `{row}` not found in `{rel_path}`",
                    schema.name
                ));
            }
        }
    }

    assert!(
        broken.is_empty(),
        "built-in tool descriptions cite missing orbit skill references/sections:\n{}",
        broken.join("\n")
    );
}

#[cfg(unix)]
#[test]
fn tool_run_single_field_projects_array_elements_and_keeps_bare_field_wrapping() {
    use std::os::unix::fs::PermissionsExt;

    let temp = tempdir().unwrap();
    let home = temp.path().join("home");
    let work = temp.path().join("work");
    std::fs::create_dir_all(&home).unwrap();
    git_repo::init(&work);
    orbit_at_home(&work, &home)
        .args(["workspace", "init", "--name", "single-field-array"])
        .assert()
        .success();
    orbit_core::composition::seed_identity(&home.join(".orbit")).expect("machine identity");

    let executable = work.join("array-tool");
    std::fs::write(
        &executable,
        "#!/bin/sh\nprintf '[{\"id\":1,\"name\":\"alpha\"},{\"id\":2,\"name\":\"beta\"}]\\n'\n",
    )
    .unwrap();
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();

    let name = "qa.array_projection";
    orbit_at_home(&work, &home)
        .args([
            "tool",
            "add",
            executable.to_str().unwrap(),
            "--name",
            name,
            "--description",
            "returns a JSON array of objects",
            "--format",
            "json",
        ])
        .assert()
        .success();

    let run_json = |args: &[&str]| -> Value {
        let stdout = orbit_at_home(&work, &home)
            .args(args)
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        serde_json::from_slice(&stdout).unwrap()
    };

    assert_eq!(
        run_json(&["tool", "run", name, "--input", "{}", "--fields", "id"]),
        json!([{"id": 1}, {"id": 2}]),
        "non-bare single-field --fields on a JSON array must project each object element"
    );
    assert_eq!(
        run_json(&["tool", "run", name, "--input", "{}", "--fields", "id,name"]),
        json!([{"id": 1, "name": "alpha"}, {"id": 2, "name": "beta"}]),
    );

    let created = run_json(&[
        "tool",
        "run",
        "orbit.task.add",
        "--input",
        &json!({
            "title": "Array projection check",
            "description": "Verify single-field bare wrapping stays intact",
            "complexity": "low",
            "acceptance_criteria": ["Keep array projection"],
            "model": "codex",
        })
        .to_string(),
    ]);
    let task_id = created["id"].as_str().unwrap().to_string();
    let expected_readiness = run_json(&["task", "show", &task_id, "--json"])["readiness"].clone();

    for field in [
        "id",
        "acceptance_criteria",
        "relations",
        "readiness",
        "terminal",
    ] {
        let title = format!("Write projection {field}");
        let added = run_json(&[
            "tool",
            "run",
            "orbit.task.add",
            "--input",
            &json!({
                "title": title,
                "description": "Projection regression",
                "complexity": "low",
                "acceptance_criteria": ["Keep values"],
                "relations": [{"type": "spawned_from", "target": task_id}],
                "field": field
            })
            .to_string(),
            "--fields",
            field,
        ]);
        assert!(added.get(field).is_some(), "add {field}: {added}");
        if field == "relations" {
            assert_eq!(added[field][0]["target"], task_id);
        }
        let updated = run_json(&[
            "tool",
            "run",
            "orbit.task.update",
            "--input",
            &json!({"id": task_id, "plan": "Keep projections", "field": field}).to_string(),
            "--fields",
            field,
        ]);
        let expected = run_json(&["task", "show", &task_id, "--json"]);
        if field == "readiness" {
            assert_eq!(updated[field]["ready"], expected[field]["ready"]);
            assert_eq!(updated[field]["gaps"], expected[field]["gaps"]);
        } else if field == "terminal" {
            assert_eq!(updated[field], false);
        } else {
            assert_eq!(updated[field], expected[field], "update {field}: {updated}");
        }
    }

    assert_eq!(
        run_json(&[
            "tool",
            "run",
            "orbit.task.show",
            "--input",
            &json!({"id": task_id, "field": "title"}).to_string(),
            "--fields",
            "title",
        ]),
        json!({"title": "Array projection check"}),
    );
    assert_eq!(
        run_json(&[
            "tool",
            "run",
            "orbit.task.show",
            "--input",
            &json!({"id": task_id, "field": "acceptance_criteria"}).to_string(),
            "--fields",
            "acceptance_criteria",
        ]),
        json!({"acceptance_criteria": ["Keep array projection"]}),
    );
    assert_eq!(
        run_json(&[
            "tool",
            "run",
            "orbit.task.show",
            "--input",
            &json!({"id": task_id, "field": "readiness"}).to_string(),
            "--fields",
            "readiness",
        ]),
        json!({"readiness": expected_readiness}),
    );

    // A bare value is keyed under the input `field` name before CLI
    // `--fields` filtering: a mismatched single selection drops it to {}
    // instead of mislabeling it, and a multi-field selection that names
    // the projected field keeps it whole.
    let with_relations = run_json(&[
        "tool",
        "run",
        "orbit.task.add",
        "--input",
        &json!({
            "title": "Bare relations parent check",
            "description": "Carries a relation for bare projection checks",
            "complexity": "low",
            "acceptance_criteria": ["Keep relations"],
            "relations": [{"type": "spawned_from", "target": task_id}],
            "model": "codex",
        })
        .to_string(),
    ]);
    let relation_task_id = with_relations["id"].as_str().unwrap().to_string();
    let relation_expected = run_json(&["task", "show", &relation_task_id, "--json"]);
    assert_eq!(relation_expected["relations"][0]["target"], task_id);
    let expected = run_json(&["task", "show", &task_id, "--json"]);

    for (tool, input) in [
        ("orbit.task.show", json!({"id": task_id, "field": "status"})),
        (
            "orbit.task.show",
            json!({"id": task_id, "field": "readiness"}),
        ),
        (
            "orbit.task.update",
            json!({"id": task_id, "plan": "Keep projections", "field": "status"}),
        ),
        (
            "orbit.task.update",
            json!({"id": task_id, "plan": "Keep projections", "field": "readiness"}),
        ),
    ] {
        let fields = if input["field"] == "status" {
            "id"
        } else {
            "title"
        };
        assert_eq!(
            run_json(&[
                "tool",
                "run",
                tool,
                "--input",
                &input.to_string(),
                "--fields",
                fields,
            ]),
            json!({}),
            "mismatched single --fields must drop the bare value: {tool} {input}"
        );
    }
    assert_eq!(
        run_json(&[
            "tool",
            "run",
            "orbit.task.add",
            "--input",
            &json!({
                "title": "Mismatched bare add check",
                "description": "Verify mismatched bare wrapping on add",
                "complexity": "low",
                "acceptance_criteria": ["Drop mismatched bare value"],
                "model": "codex",
                "field": "status"
            })
            .to_string(),
            "--fields",
            "id",
        ]),
        json!({}),
        "mismatched single --fields on add must drop the bare value"
    );

    assert_eq!(
        run_json(&[
            "tool",
            "run",
            "orbit.task.show",
            "--input",
            &json!({"id": relation_task_id, "field": "relations"}).to_string(),
            "--fields",
            "relations,id",
        ]),
        json!({"relations": relation_expected["relations"]}),
    );
    assert_eq!(
        run_json(&[
            "tool",
            "run",
            "orbit.task.show",
            "--input",
            &json!({"id": task_id, "field": "readiness"}).to_string(),
            "--fields",
            "readiness,id",
        ]),
        json!({"readiness": expected["readiness"]}),
    );
    assert_eq!(
        run_json(&[
            "tool",
            "run",
            "orbit.task.show",
            "--input",
            &json!({"id": task_id, "field": "status"}).to_string(),
            "--fields",
            "status,id",
        ]),
        json!({"status": expected["status"]}),
    );
    assert_eq!(
        run_json(&[
            "tool",
            "run",
            "orbit.task.update",
            "--input",
            &json!({"id": relation_task_id, "plan": "Keep projections", "field": "relations"})
                .to_string(),
            "--fields",
            "relations,id",
        ]),
        json!({"relations": relation_expected["relations"]}),
    );
    let multi_readiness = run_json(&[
        "tool",
        "run",
        "orbit.task.update",
        "--input",
        &json!({"id": task_id, "plan": "Keep projections", "field": "readiness"}).to_string(),
        "--fields",
        "readiness,id",
    ]);
    assert_eq!(
        multi_readiness["readiness"]["ready"], expected["readiness"]["ready"],
        "{multi_readiness}"
    );
    assert_eq!(
        multi_readiness["readiness"]["gaps"], expected["readiness"]["gaps"],
        "{multi_readiness}"
    );
    assert_eq!(
        run_json(&[
            "tool",
            "run",
            "orbit.task.update",
            "--input",
            &json!({"id": task_id, "plan": "Keep projections", "field": "status"}).to_string(),
            "--fields",
            "status,id",
        ]),
        json!({"status": expected["status"]}),
    );
}

#[test]
fn tool_run_treats_null_projection_keys_as_absent_and_leaves_malformed_guarded_fields_to_the_tool()
{
    let temp = tempdir().unwrap();
    let home = temp.path().join("home");
    let work = temp.path().join("work");
    std::fs::create_dir_all(&home).unwrap();
    git_repo::init(&work);
    orbit_at_home(&work, &home)
        .args(["workspace", "init", "--name", "null-projection-keys"])
        .assert()
        .success();
    orbit_core::composition::seed_identity(&home.join(".orbit")).expect("machine identity");

    let run_json = |args: &[&str]| -> Value {
        let stdout = orbit_at_home(&work, &home)
            .args(args)
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        serde_json::from_slice(&stdout).unwrap()
    };

    let parent_id = run_json(&[
        "tool",
        "run",
        "orbit.task.add",
        "--input",
        &json!({
            "title": "Null projection parent",
            "description": "Relation target for the null projection check",
            "complexity": "low",
            "acceptance_criteria": ["Exist as a relation target"],
            "model": "codex",
        })
        .to_string(),
    ])["id"]
        .as_str()
        .unwrap()
        .to_string();

    // A JSON null `field` is an absent key for every task write, as the MCP path already treats it.
    let created = run_json(&[
        "tool",
        "run",
        "orbit.task.add",
        "--input",
        &json!({
            "title": "Null projection keys",
            "description": "JSON null projection keys are absent",
            "complexity": "low",
            "acceptance_criteria": ["Accept null projection keys"],
            "model": "codex",
            "relations": [{"type": "spawned_from", "target": parent_id}],
            "field": null,
        })
        .to_string(),
        "--fields",
        "id",
    ]);
    let task_id = created["id"].as_str().unwrap().to_string();

    run_json(&[
        "tool",
        "run",
        "orbit.task.update",
        "--input",
        &json!({"id": task_id, "plan": "Accept null field", "field": null}).to_string(),
    ]);
    let with_comments = run_json(&[
        "tool",
        "run",
        "orbit.task.update",
        "--input",
        &json!({"id": task_id, "plan": "Accept null field", "field": null}).to_string(),
        "--fields",
        "comments",
    ]);
    assert!(with_comments.get("comments").is_some(), "{with_comments}");

    // A JSON null `fields` is absent too, so the bare `field` answer keeps its wrapping.
    let readiness = run_json(&[
        "tool",
        "run",
        "orbit.task.update",
        "--input",
        &json!({"id": task_id, "plan": "Keep readiness", "fields": null, "field": "readiness"})
            .to_string(),
        "--fields",
        "readiness",
    ]);
    let expected = run_json(&["task", "show", &task_id, "--json"]);
    assert_eq!(
        readiness["readiness"]["ready"], expected["readiness"]["ready"],
        "{readiness}"
    );
    assert_eq!(
        readiness["readiness"]["gaps"], expected["readiness"]["gaps"],
        "{readiness}"
    );

    let relations = run_json(&[
        "tool",
        "run",
        "orbit.task.update",
        "--input",
        &json!({"id": task_id, "plan": "Keep relations", "fields": null, "field": "relations"})
            .to_string(),
        "--fields",
        "relations",
    ]);
    let expected = run_json(&["task", "show", &task_id, "--json"]);
    assert_eq!(relations["relations"], expected["relations"], "{relations}");
    assert_eq!(
        run_json(&[
            "tool",
            "run",
            "orbit.task.show",
            "--input",
            &json!({"id": task_id, "fields": null, "field": "relations"}).to_string(),
            "--fields",
            "relations",
        ]),
        json!({"relations": expected["relations"]}),
    );

    // A null or malformed `field` on a guarded create reaches the tool, which
    // names it as an unknown field in guarded mode.
    for (index, field) in [json!(null), json!(123), json!("")].into_iter().enumerate() {
        orbit_at_home(&work, &home)
            .args([
                "tool",
                "run",
                "orbit.task.add",
                "--input",
                &json!({
                    "workspace": work.to_str().unwrap(),
                    "request_id": format!("null-projection-{index}"),
                    "title": "Guarded malformed field",
                    "description": "Guarded writes refuse an unknown field",
                    "acceptance_criteria": ["Refuse the field"],
                    "model": "codex",
                    "field": field,
                })
                .to_string(),
            ])
            .assert()
            .failure()
            .stderr(predicate::str::contains("unknown field 'field'"));
    }
    let snapshot = run_json(&[
        "tool",
        "run",
        "orbit.task.show",
        "--input",
        &json!({"workspace": work.to_str().unwrap(), "id": task_id, "snapshot": true}).to_string(),
    ]);
    let revision = snapshot["revision"].clone();
    // An ignored `limit` makes a bare snapshot projection answer `value` and
    // `note`, which `--fields` selects as they are.
    assert_eq!(
        run_json(&[
            "tool",
            "run",
            "orbit.task.show",
            "--input",
            &json!({
                "workspace": work.to_str().unwrap(),
                "id": task_id,
                "snapshot": true,
                "field": "revision",
                "limit": 1,
            })
            .to_string(),
            "--fields",
            "value,note",
        ]),
        json!({"value": revision, "note": "limit was ignored for snapshot: true"}),
    );
    for (index, field) in [json!(null), json!(123), json!("")].into_iter().enumerate() {
        orbit_at_home(&work, &home)
            .args([
                "tool",
                "run",
                "orbit.task.update",
                "--input",
                &json!({
                    "workspace": work.to_str().unwrap(),
                    "request_id": format!("null-projection-edit-{index}"),
                    "id": task_id,
                    "expected_revision": revision,
                    "title": "Guarded edit refuses the malformed field",
                    "field": field,
                })
                .to_string(),
            ])
            .assert()
            .failure()
            .stderr(predicate::str::contains("unknown field 'field'"));
    }
}

#[cfg(unix)]
#[test]
fn tool_doctor_emits_nonzero_issue_notice_through_output_sink() {
    use std::os::unix::fs::PermissionsExt;

    let temp = tempdir().unwrap();
    let home = temp.path().join("home");
    let work = temp.path().join("work");
    std::fs::create_dir_all(&home).unwrap();
    git_repo::seal_lookup_boundary(&work);

    let executable = work.join("disabled-doctor-tool");
    std::fs::write(&executable, "#!/bin/sh\nprintf '{\"ok\":true}\\n'\n").unwrap();
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();

    let name = "qa.doctor_notice";
    orbit_at_home(&work, &home)
        .args([
            "tool",
            "add",
            executable.to_str().unwrap(),
            "--name",
            name,
            "--description",
            "disabled fixture for tool doctor",
            "--format",
            "json",
        ])
        .assert()
        .success();
    orbit_at_home(&work, &home)
        .args(["tool", "disable", name, "--format", "json"])
        .assert()
        .success();

    let plain = orbit_at_home(&work, &home)
        .args(["tool", "doctor", "--format", "plain"])
        .assert()
        .success()
        .get_output()
        .clone();
    let plain_stdout = String::from_utf8_lossy(&plain.stdout);
    let plain_stderr = String::from_utf8_lossy(&plain.stderr);
    assert!(plain_stdout.contains(name), "{plain_stdout}");
    assert!(
        !plain_stdout.contains("issue(s) found."),
        "notice belongs on stderr: {plain_stdout}"
    );
    assert!(
        plain_stderr.contains("1 issue(s) found."),
        "expected issue notice on stderr: {plain_stderr}"
    );

    let json_out = orbit_at_home(&work, &home)
        .args(["tool", "doctor", "--format", "json"])
        .assert()
        .success()
        .get_output()
        .clone();
    let parsed: Value = serde_json::from_slice(&json_out.stdout).unwrap();
    assert!(parsed.is_array(), "{parsed}");
    assert!(
        String::from_utf8_lossy(&json_out.stderr).contains("1 issue(s) found."),
        "{}",
        String::from_utf8_lossy(&json_out.stderr)
    );

    let ndjson_out = orbit_at_home(&work, &home)
        .args(["tool", "doctor", "--format", "ndjson"])
        .assert()
        .success()
        .get_output()
        .clone();
    for line in String::from_utf8_lossy(&ndjson_out.stdout).lines() {
        serde_json::from_str::<Value>(line).unwrap();
    }
    assert!(
        String::from_utf8_lossy(&ndjson_out.stderr).contains("1 issue(s) found."),
        "{}",
        String::from_utf8_lossy(&ndjson_out.stderr)
    );

    let table = orbit_at_home(&work, &home)
        .env("TERM", "xterm")
        .env("CLICOLOR_FORCE", "1")
        .env_remove("NO_COLOR")
        .args(["tool", "doctor", "--format", "table"])
        .assert()
        .success()
        .get_output()
        .clone();
    let table_stdout = String::from_utf8_lossy(&table.stdout);
    let table_stderr = String::from_utf8_lossy(&table.stderr);
    assert!(
        table_stdout.contains(name) && !table_stdout.contains("issue(s) found."),
        "{table_stdout}"
    );
    assert!(
        table_stderr.contains("1 issue(s) found.") && !table_stderr.contains("\x1b["),
        "redirected notice stays unstyled via Block::notice: {table_stderr:?}"
    );
}

#[test]
fn tool_call_state_help_matches_states_and_table_columns() {
    let temp = tempdir().unwrap();
    let home = temp.path().join("home");
    let work = temp.path().join("work");
    std::fs::create_dir_all(&home).unwrap();
    git_repo::seal_lookup_boundary(&work);

    let out = orbit_at_home(&work, &home)
        .args(["tool", "call-state", "--help"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let help = String::from_utf8_lossy(&out);
    for expected in [
        "pending",
        "completed",
        "unsettled",
        "unresolved",
        "key",
        "tool",
        "state",
        "claim time",
        "execution",
        "`--json`",
        "`input_digest`",
    ] {
        assert!(
            help.contains(expected),
            "orbit tool call-state --help missing `{expected}`:\n{help}"
        );
    }
}
