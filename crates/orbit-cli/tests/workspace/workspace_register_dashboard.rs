//! [ORB-30351] `POST /api/workspaces`, the dashboard's replica registration,
//! served by `orbit web serve` for a fleet whose owner is a real Orbit
//! installation reached through the fleet's fake `ssh` (see `host_fleet`).
//!
//! Each refusal leaves the registry and the host file as they were; an
//! accepted registration writes what `orbit workspace init --role replica`
//! writes, and every request leaves one `dashboard.operations` row.

use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};

use crate::git_repo;
use crate::host_dashboard::{Dashboard, ok, refused};
use crate::host_fleet::Fleet;

const REMOTE: &str = "https://github.com/example/onboard.git";

/// The registry and host file bytes a refusal must leave as found.
fn written(fleet: &Fleet) -> (Option<Vec<u8>>, Option<Vec<u8>>) {
    (
        fs::read(fleet.local.home.join(".orbit/workspaces.json")).ok(),
        fleet.hosts_bytes(),
    )
}

fn checkout(fleet: &Fleet, name: &str, origin: Option<&str>) -> PathBuf {
    let path = fleet.local.home.join(name);
    git_repo::init(&path);
    if let Some(origin) = origin {
        git_repo::run(&path, &["remote", "add", "origin", origin]);
    }
    path.canonicalize().expect("canonical checkout")
}

fn request(root: &Path, owner: &str, name: &str) -> Value {
    json!({
        "root": root,
        "owner": owner,
        "workspace": {
            "id": format!("ws_{name}"),
            "name": name,
            "base_branch": "main",
            "ship_mode": "pr",
            "git_remote": REMOTE,
        },
    })
}

fn with(mut body: Value, key: &str, value: Value) -> Value {
    body[key] = value;
    body
}

fn register_rows(fleet: &Fleet) -> Vec<Value> {
    let output = fleet.orbit_ok(
        &fleet.local_repo,
        &[
            "audit",
            "list",
            "--kind",
            "workspace.register",
            "--limit",
            "200",
            "--json",
        ],
    );
    let listed: Value = serde_json::from_slice(&output.stdout).expect("audit list JSON");
    let mut rows = listed
        .as_array()
        .cloned()
        .unwrap_or_else(|| listed["events"].as_array().cloned().expect("audit rows"));
    rows.reverse();
    rows
}

fn arguments(row: &Value) -> Value {
    serde_json::from_str(row["arguments_json"].as_str().expect("arguments_json"))
        .expect("arguments JSON")
}

#[test]
fn dashboard_registers_a_replica_and_refuses_without_writing() {
    let fleet = Fleet::new();
    let alpha = fleet.install("alpha", "alpha", "AL");
    let beta = fleet.install("beta", "beta", "BE");
    fleet.route("alpha", &alpha, "plain");
    fleet.route("beta", &beta, "plain");
    let root = checkout(&fleet, "onboard", Some(REMOTE));
    let dashboard = Dashboard::start(&fleet, true);
    let body = request(&root, &alpha.machine_id, "onboard");
    let mut requests = 0;

    // Each refusal is typed and leaves the registry and host file as found.
    let plain = fleet.local.home.join("plain-dir");
    orbit_common::fs::io::create_private_dir_all(&plain).expect("plain dir");
    let no_origin = checkout(&fleet, "no-origin", None);
    let other_remote = {
        let mut body = body.clone();
        body["workspace"]["git_remote"] = json!("https://github.com/example/other.git");
        body
    };
    let before = written(&fleet);
    for (body, status, code) in [
        (
            with(body.clone(), "root", json!("/no/such/checkout")),
            422,
            "root_missing",
        ),
        (
            with(body.clone(), "root", json!(plain)),
            422,
            "not_git_work_tree",
        ),
        (
            with(body.clone(), "root", json!(no_origin)),
            422,
            "origin_missing",
        ),
        (other_remote, 422, "origin_mismatch"),
        (
            with(body.clone(), "owner", json!(fleet.local.machine_id)),
            422,
            "owner_is_local",
        ),
        (
            with(body.clone(), "role", json!("owner")),
            400,
            "role_not_replica",
        ),
        // An `owner_ssh` answering as another machine adds no entry and
        // registers nothing.
        (
            with(body.clone(), "owner_ssh", json!("beta")),
            409,
            "host_identity_mismatch",
        ),
    ] {
        refused(
            dashboard.send("POST", "/api/workspaces", Some(body)),
            status,
            code,
        );
        requests += 1;
        assert_eq!(written(&fleet), before, "{code} writes nothing");
    }
    // A redaction placeholder or unparseable redacted remote is the owner's
    // remote. It is not a mismatch of this checkout's `origin`.
    for remote in ["***", "<local-path>", "***@github.com:"] {
        let mut redacted = body.clone();
        redacted["workspace"]["git_remote"] = json!(remote);
        let refusal = refused(
            dashboard.send("POST", "/api/workspaces", Some(redacted)),
            400,
            "invalid_input",
        );
        requests += 1;
        let message = refusal["error"].as_str().expect("error");
        assert!(
            message.contains("redacted")
                && message.contains("terminal")
                && !message.contains("origin"),
            "{remote}: {message}"
        );
        assert_eq!(written(&fleet), before, "{remote} writes nothing");
    }
    // There is no `force`.
    refused(
        dashboard.send(
            "POST",
            "/api/workspaces",
            Some(with(body.clone(), "force", json!(true))),
        ),
        400,
        "invalid_input",
    );
    assert_eq!(written(&fleet), before);

    // A redacted URL that is still a Git remote matches the checkout origin.
    let mut matching = body.clone();
    matching["workspace"]["git_remote"] = json!("https://***@github.com/example/onboard.git");
    let matching_dry = ok(dashboard.send(
        "POST",
        "/api/workspaces",
        Some(with(matching, "dry_run", json!(true))),
    ));
    requests += 1;
    assert_eq!(matching_dry["outcome"], "would_register", "{matching_dry}");
    assert_eq!(
        written(&fleet),
        before,
        "a matching redacted remote writes nothing"
    );

    // A dry run reports what it would write and writes nothing.
    let alpha_entry = with(body.clone(), "owner_ssh", json!("alpha"));
    let dry = ok(dashboard.send(
        "POST",
        "/api/workspaces",
        Some(with(alpha_entry.clone(), "dry_run", json!(true))),
    ));
    requests += 1;
    assert_eq!(dry["outcome"], "would_register", "{dry}");
    assert_eq!(dry["gitignore_entry_added"], true, "{dry}");
    assert_eq!(dry["host_entry"], "would_add", "{dry}");
    assert_eq!(
        dry["writes"],
        json!([
            "host_entry",
            "registry",
            "coordination",
            "orbit_dir",
            "gitignore"
        ])
    );
    assert_eq!(written(&fleet), before, "a dry run writes nothing");
    assert!(!root.join(".gitignore").exists());

    // The registration adds the owner's entry and the replica, as init does.
    let (status, registered) = dashboard.send("POST", "/api/workspaces", Some(alpha_entry));
    requests += 1;
    assert_eq!(status, 201, "{registered}");
    assert_eq!(registered["outcome"], "registered");
    assert_eq!(registered["host_entry_added"], true, "{registered}");
    let hosts = fleet.json(&["host", "list", "--json"]);
    assert!(
        hosts["hosts"]
            .as_array()
            .expect("hosts")
            .iter()
            .any(|host| host["machine_id"] == alpha.machine_id),
        "{hosts}"
    );
    let registry: Value =
        serde_json::from_slice(&written(&fleet).0.expect("registry")).expect("registry JSON");
    let row = registry["checkouts"]
        .as_array()
        .expect("checkouts")
        .iter()
        .find(|checkout| checkout["workspace_id"] == "ws_onboard")
        .expect("registered checkout")
        .clone();
    assert_eq!(row["role"], "replica", "{row}");
    assert_eq!(row["owner_machine_id"], alpha.machine_id, "{row}");
    assert!(root.join(".orbit/config.yaml").exists());
    assert!(
        fs::read_to_string(root.join(".gitignore"))
            .expect("gitignore")
            .lines()
            .any(|line| line == ".orbit/")
    );

    // The same request answers with the registration and writes nothing.
    let after = written(&fleet);
    let again = ok(dashboard.send("POST", "/api/workspaces", Some(body.clone())));
    requests += 1;
    assert_eq!(again["outcome"], "already_registered", "{again}");
    assert_eq!(again["host_entry"], "present", "{again}");
    assert_eq!(written(&fleet), after);
    let mut changed = body.clone();
    changed["workspace"]["base_branch"] = json!("dev");
    refused(
        dashboard.send("POST", "/api/workspaces", Some(changed)),
        409,
        "path_registered",
    );
    requests += 1;
    assert_eq!(written(&fleet), after);

    // An operator's malformed body is refused as invalid input and, never
    // reaching the registration, leaves no row.
    let (status, malformed) = dashboard.send("POST", "/api/workspaces", Some(json!("not a body")));
    assert_eq!(status, 400, "{malformed}");
    assert_eq!(malformed["code"], "invalid_input", "{malformed}");
    assert_eq!(written(&fleet), after);

    // A session without the operator capability is refused before the body,
    // whether the body is valid or malformed, and each leaves one denied row.
    let agent = Dashboard::start(&fleet, false);
    let other = checkout(&fleet, "denied", Some(REMOTE));
    for denied_body in [
        request(&other, &alpha.machine_id, "denied"),
        json!("not even a body"),
    ] {
        refused(
            agent.send("POST", "/api/workspaces", Some(denied_body)),
            403,
            "authorization_denied",
        );
        requests += 1;
        assert_eq!(written(&fleet), after);
    }
    drop(agent);

    let rows = register_rows(&fleet);
    assert_eq!(rows.len(), requests, "one row per request: {rows:#?}");
    for row in &rows {
        assert_eq!(row["command"], "dashboard.operations", "{row}");
    }
    let accepted_row = &rows[requests - 5];
    assert_eq!(accepted_row["workspace_id"], "ws_onboard", "{accepted_row}");
    let accepted = arguments(accepted_row);
    assert_eq!(accepted["workspace"], "ws_onboard", "{accepted}");
    assert_eq!(accepted["owner"], alpha.machine_id, "{accepted}");
    assert_eq!(accepted["root"], json!(root), "{accepted}");
    assert_eq!(accepted["host_entry_added"], true, "{accepted}");
    assert!(accepted["caller"].is_string(), "{accepted}");
    for denied in &rows[requests - 2..] {
        assert_eq!(denied["status"], "denied", "{denied}");
        assert_eq!(arguments(denied).get("workspace"), None, "{denied}");
    }
}

#[test]
fn a_replica_registered_without_owner_ssh_fails_its_owner_host_row() {
    let fleet = Fleet::new();
    let alpha = fleet.install("alpha", "alpha", "AL");
    let root = checkout(&fleet, "solo", Some(REMOTE));
    let dashboard = Dashboard::start(&fleet, true);
    let registered = ok(dashboard.send(
        "POST",
        "/api/workspaces",
        Some(request(&root, &alpha.machine_id, "solo")),
    ));
    assert_eq!(registered["outcome"], "registered", "{registered}");
    assert_eq!(registered["host_entry"], "missing", "{registered}");
    assert!(fleet.hosts_bytes().is_none(), "no host entry is written");

    // The report opens the store write-free; a writable command creates it.
    fleet.orbit(&root, &["task", "list"]);
    let output = fleet.orbit(&root, &["workspace", "readiness", "--json"]);
    let report: Value = serde_json::from_slice(&output.stdout).expect("readiness JSON");
    let row = report["rows"]
        .as_array()
        .expect("rows")
        .iter()
        .find(|row| row["name"] == "owner-host")
        .expect("owner-host row")
        .clone();
    assert_eq!(row["state"], "fail", "{row}");
    assert!(
        row["fix"]
            .as_str()
            .is_some_and(|fix| fix.contains("orbit host add")),
        "{row}"
    );
}

#[test]
fn a_credentialed_origin_is_refused_before_the_owner_host_entry_is_written() {
    let fleet = Fleet::new();
    let alpha = fleet.install("alpha", "alpha", "AL");
    fleet.route("alpha", &alpha, "plain");
    let root = checkout(
        &fleet,
        "secret",
        Some("https://user:hunter2@github.com/example/onboard.git"),
    );
    let dashboard = Dashboard::start(&fleet, true);
    let body = with(
        request(&root, &alpha.machine_id, "secret"),
        "owner_ssh",
        json!("alpha"),
    );
    let before = written(&fleet);
    assert!(
        fleet.hosts_bytes().is_none(),
        "the fleet starts with no host file"
    );

    // The dry run refuses what the real request would, and neither writes.
    for dry_run in [true, false] {
        let (status, answer) = dashboard.send(
            "POST",
            "/api/workspaces",
            Some(with(body.clone(), "dry_run", json!(dry_run))),
        );
        assert_eq!(status, 400, "dry_run {dry_run}: {answer}");
        assert_eq!(answer["code"], "invalid_input", "{answer}");
        assert!(!answer.to_string().contains("hunter2"), "{answer}");
        assert_eq!(written(&fleet), before, "dry_run {dry_run} writes nothing");
    }
    assert!(fleet.hosts_bytes().is_none(), "no host entry is written");

    let rows = register_rows(&fleet);
    assert_eq!(rows.len(), 2, "one row per request: {rows:#?}");
    for row in &rows {
        assert_eq!(arguments(row)["host_entry_added"], false, "{row}");
    }
}

#[test]
fn a_retained_other_identity_is_refused_before_the_owner_host_entry_is_written() {
    let fleet = Fleet::new();
    let alpha = fleet.install("alpha", "alpha", "AL");
    fleet.route("alpha", &alpha, "plain");
    let root = checkout(&fleet, "retained", Some(REMOTE));
    // What registry-only removal leaves behind: the checkout's identity file
    // names a workspace other than the one requested.
    let orbit_dir = root.join(".orbit");
    orbit_common::fs::io::create_private_dir_all(&orbit_dir).expect("orbit dir");
    fs::write(
        orbit_dir.join("config.yaml"),
        "schema_version: 1\nworkspace_id: ws_formerly\n",
    )
    .expect("retained identity");
    let dashboard = Dashboard::start(&fleet, true);
    let body = with(
        request(&root, &alpha.machine_id, "retained"),
        "owner_ssh",
        json!("alpha"),
    );
    let before = written(&fleet);
    assert!(
        fleet.hosts_bytes().is_none(),
        "the fleet starts with no host file"
    );

    // The dry run refuses what the real request would, and neither writes.
    for dry_run in [true, false] {
        let (status, answer) = dashboard.send(
            "POST",
            "/api/workspaces",
            Some(with(body.clone(), "dry_run", json!(dry_run))),
        );
        assert_eq!(status, 409, "dry_run {dry_run}: {answer}");
        assert_eq!(answer["code"], "identity_conflict", "{answer}");
        assert_eq!(written(&fleet), before, "dry_run {dry_run} writes nothing");
    }
    assert!(fleet.hosts_bytes().is_none(), "no host entry is written");

    let rows = register_rows(&fleet);
    assert_eq!(rows.len(), 2, "one row per request: {rows:#?}");
    for row in &rows {
        assert_eq!(arguments(row)["host_entry_added"], false, "{row}");
    }
}

/// Strip the logical owner from the local workspace, as a registry written
/// before this machine had an identity records it. Loading the registry then
/// migrates it (validation fills the owner back in).
fn strip_local_owner(fleet: &Fleet) {
    let path = fleet.local.home.join(".orbit/workspaces.json");
    let mut registry: Value =
        serde_json::from_slice(&fs::read(&path).expect("registry")).expect("registry JSON");
    for workspace in registry["workspaces"].as_array_mut().expect("workspaces") {
        workspace
            .as_object_mut()
            .expect("workspace")
            .remove("owner_machine_id");
    }
    fs::write(
        &path,
        serde_json::to_vec_pretty(&registry).expect("registry bytes"),
    )
    .expect("write registry");
}

#[test]
fn a_preview_and_a_refusal_leave_a_registry_needing_migration_unwritten() {
    let fleet = Fleet::new();
    let alpha = fleet.install("alpha", "alpha", "AL");
    fleet.route("alpha", &alpha, "plain");
    let retained = checkout(&fleet, "retained", Some(REMOTE));
    let orbit_dir = retained.join(".orbit");
    orbit_common::fs::io::create_private_dir_all(&orbit_dir).expect("orbit dir");
    fs::write(
        orbit_dir.join("config.yaml"),
        "schema_version: 1\nworkspace_id: ws_formerly\n",
    )
    .expect("retained identity");
    let fresh = checkout(&fleet, "fresh", Some(REMOTE));
    // Starting the server migrates a registry that needs it, so strip the
    // owner once the server runs.
    let dashboard = Dashboard::start(&fleet, true);
    strip_local_owner(&fleet);
    let stripped = written(&fleet);
    assert!(
        !String::from_utf8_lossy(&stripped.0.clone().expect("registry"))
            .contains("owner_machine_id\": \"hm_"),
        "the registry needs owner canonicalization before the requests"
    );

    // A retained-identity refusal, before and after the dry-run flag.
    let conflicting = with(
        request(&retained, &alpha.machine_id, "retained"),
        "owner_ssh",
        json!("alpha"),
    );
    for dry_run in [true, false] {
        let (status, answer) = dashboard.send(
            "POST",
            "/api/workspaces",
            Some(with(conflicting.clone(), "dry_run", json!(dry_run))),
        );
        assert_eq!(status, 409, "dry_run {dry_run}: {answer}");
        assert_eq!(answer["code"], "identity_conflict", "{answer}");
        assert_eq!(
            written(&fleet),
            stripped,
            "refusal {dry_run} writes nothing"
        );
    }

    // A valid dry run reports and leaves the bytes as they were.
    let valid = request(&fresh, &alpha.machine_id, "fresh");
    let dry = ok(dashboard.send(
        "POST",
        "/api/workspaces",
        Some(with(valid.clone(), "dry_run", json!(true))),
    ));
    assert_eq!(dry["outcome"], "would_register", "{dry}");
    assert_eq!(written(&fleet), stripped, "a dry run writes nothing");

    // The accepted registration persists, and writes its audit row.
    let (status, registered) = dashboard.send("POST", "/api/workspaces", Some(valid));
    assert_eq!(status, 201, "{registered}");
    assert_eq!(registered["outcome"], "registered", "{registered}");
    let registry: Value =
        serde_json::from_slice(&written(&fleet).0.expect("registry")).expect("registry JSON");
    assert!(
        registry["checkouts"]
            .as_array()
            .expect("checkouts")
            .iter()
            .any(|checkout| checkout["workspace_id"] == "ws_fresh"
                && checkout["role"] == "replica"),
        "{registry}"
    );
    let rows = register_rows(&fleet);
    assert_eq!(rows.len(), 4, "one row per request: {rows:#?}");
    assert_eq!(rows[3]["workspace_id"], "ws_fresh", "{:#?}", rows[3]);
    assert_eq!(arguments(&rows[3])["outcome"], "registered");
}
