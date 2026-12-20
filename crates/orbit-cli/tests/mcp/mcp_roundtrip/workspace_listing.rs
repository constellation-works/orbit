//! Workspace listing reads one registry snapshot and never writes it: not a
//! checkout status change on the CLI, and not a pending schema migration on
//! direct or federated MCP. Each surface keeps its own row selection.

use super::*;

const REMOTE_OWNER: &str = "hm_remote_owner";

/// The fixture's `initial` registry (its owner checkout) plus an active
/// replica, a checkoutless catalog entry and an owner checkout whose root is
/// gone. With `legacy`, the owner row omits its `owner_machine_id`, which an
/// ordinary load migrates.
fn write_listing_fixture(workspace: &McpWorkspace, initial: &Value, legacy: bool) -> Vec<u8> {
    let path = workspace.home.join(".orbit/workspaces.json");
    let mut registry = initial.clone();
    let owner = registry["workspaces"][0].clone();
    let local_machine = owner["owner_machine_id"].clone();
    let row =
        |id: &str, owner_machine_id: &Value, git_remote: Option<&str>, ship_mode: Option<&str>| {
            let mut row = owner.clone();
            row["id"] = json!(format!("ws_{id}"));
            row["name"] = json!(id);
            row["owner_machine_id"] = owner_machine_id.clone();
            if let Some(remote) = git_remote {
                row["git_remote"] = json!(remote);
            }
            if let Some(mode) = ship_mode {
                row["ship_mode"] = json!(mode);
            }
            row
        };
    let replica_root = workspace.home.join("replica-checkout");
    orbit_common::fs::io::create_private_dir_all(&replica_root).expect("replica checkout");
    let gone_root = workspace.home.join("gone-checkout");
    for (id, owner_machine_id, git_remote, ship_mode) in [
        (
            "replica",
            json!(REMOTE_OWNER),
            Some("https://operator:fixture-secret@github.com/example/replica.git"),
            None,
        ),
        (
            "catalog",
            json!(REMOTE_OWNER),
            Some("/private/catalog/repo"),
            Some("local"),
        ),
        ("gone", local_machine, Some("/private/gone/repo"), None),
    ] {
        array_mut(&mut registry, "workspaces").push(row(
            id,
            &owner_machine_id,
            git_remote,
            ship_mode,
        ));
    }
    let checkouts = array_mut(&mut registry, "checkouts");
    checkouts.push(json!({
        "workspace_id": "ws_replica", "repo_root": replica_root,
        "orbit_dir": replica_root.join(".orbit"), "role": "replica",
        "owner_machine_id": REMOTE_OWNER,
    }));
    checkouts.push(json!({
        "workspace_id": "ws_gone", "repo_root": gone_root,
        "orbit_dir": gone_root.join(".orbit"), "role": "owner",
    }));
    if legacy {
        registry["workspaces"][0]
            .as_object_mut()
            .expect("owner row")
            .remove("owner_machine_id");
    }
    let bytes = serde_json::to_vec_pretty(&registry).expect("serialize registry");
    orbit_common::fs::io::atomic_write_bytes(&path, &bytes).expect("write registry");
    bytes
}

fn array_mut<'a>(value: &'a mut Value, key: &str) -> &'a mut Vec<Value> {
    value[key].as_array_mut().expect("registry array")
}

fn ids(rows: &[Value]) -> Vec<&str> {
    rows.iter()
        .map(|row| row["id"].as_str().expect("row id"))
        .collect()
}

fn listing_without_updated_at(listing: &Value) -> Value {
    let mut listing = listing.clone();
    for row in listing["workspaces"]
        .as_array_mut()
        .expect("workspace rows")
    {
        row.as_object_mut()
            .expect("workspace row")
            .remove("updated_at");
    }
    listing
}

fn keys(row: &Value) -> Vec<&str> {
    let mut keys = row
        .as_object()
        .expect("row object")
        .keys()
        .map(String::as_str)
        .collect::<Vec<_>>();
    keys.sort_unstable();
    keys
}

#[track_caller]
fn assert_registry_unchanged(workspace: &McpWorkspace, before: &[u8], surface: &str) {
    assert!(
        std::fs::read(workspace.home.join(".orbit/workspaces.json")).expect("read registry")
            == before,
        "{surface} must leave workspaces.json byte-for-byte unchanged"
    );
}

#[track_caller]
fn assert_workspace_list_unknown_field(error: &Value, route: &str) {
    assert_eq!(error["code"], "invalid_input", "{route}: {error}");
    let message = error["message"].as_str().expect("error message");
    assert!(
        message.contains("unknown field 'bogus_field'"),
        "{route}: {message}"
    );
    assert!(
        message.contains("Valid values: include"),
        "{route}: {message}"
    );
    assert!(
        !message.contains("Valid values: include, model"),
        "{route} exposed a wire-only key in schema guidance: {message}"
    );
}

/// A listing used to persist the status validation flipped (CLI) and pending
/// schema migrations (MCP and its federated destination).
#[test]
fn workspace_listing_keeps_row_policies_and_never_writes_the_registry() {
    let workspace = McpWorkspace::init();
    let owner_id = stdout_json(&workspace.run_ok(&["workspace", "list", "--json"]))[0]["id"]
        .as_str()
        .expect("owner workspace id")
        .to_string();
    let (machine_id, _) = machine_identity(&workspace.home);
    let initial: Value = serde_json::from_slice(
        &std::fs::read(workspace.home.join(".orbit/workspaces.json")).expect("read registry"),
    )
    .expect("parse registry");

    // CLI: the catalog, checkoutless entries included, replicas only with
    // --all, status validated against the checkout root.
    let before = write_listing_fixture(&workspace, &initial, false);
    let listed = stdout_json(&workspace.run_ok(&["workspace", "list", "--json"]));
    let rows = listed.as_array().expect("CLI rows");
    assert_eq!(ids(rows), [owner_id.as_str(), "ws_catalog", "ws_gone"]);
    assert_eq!(
        keys(&rows[0]),
        [
            "id",
            "name",
            "orbit_dir",
            "owner_machine_id",
            "repo_root",
            "role",
            "ship_mode",
            "status"
        ]
    );
    assert_eq!(rows[0]["repo_root"], json!(workspace.work));
    assert_eq!(rows[0]["role"], "owner");
    assert_eq!(rows[0]["ship_mode"], "pr");
    assert_eq!(rows[1]["ship_mode"], "local");
    for key in ["role", "repo_root", "orbit_dir"] {
        assert_eq!(rows[1][key], Value::Null, "checkoutless {key}: {listed}");
    }
    assert_eq!(rows[2]["status"], "invalid", "{listed}");
    assert!(
        rows.iter().all(|row| row.get("git_remote").is_none()),
        "CLI workspace list omits git_remote: {listed}"
    );
    let all = stdout_json(&workspace.run_ok(&["workspace", "list", "--all", "--json"]));
    let all = all.as_array().expect("CLI --all rows");
    assert_eq!(
        ids(all),
        [owner_id.as_str(), "ws_replica", "ws_catalog", "ws_gone"]
    );
    assert_eq!(all[1]["role"], "replica");
    assert_eq!(all[1]["owner_machine_id"], REMOTE_OWNER);
    assert!(all[1].get("git_remote").is_none());
    assert!(
        !serde_json::to_string(&all)
            .unwrap()
            .contains("fixture-secret")
    );
    assert_registry_unchanged(&workspace, &before, "CLI workspace list");

    // Direct MCP: active locally bound workspaces, replicas included, as the
    // Workspace wire shape without checkout paths. The owner's missing
    // `owner_machine_id` is canonicalized for the reply, not on disk.
    let before = write_listing_fixture(&workspace, &initial, true);
    let mut direct = workspace.serve();
    let listed = direct.call_tool_ok("orbit_workspace_list", json!({}));
    let with_model = direct.call_tool_ok("orbit_workspace_list", json!({ "model": "claude" }));
    assert_eq!(
        listing_without_updated_at(&listed),
        listing_without_updated_at(&with_model),
        "model attribution must not change direct listings"
    );
    let error = direct.call_tool_err("orbit_workspace_list", json!({ "bogus_field": 1 }));
    assert_workspace_list_unknown_field(&error, "direct MCP");
    let rows = array_of(&listed, "workspaces");
    assert_eq!(ids(rows), [owner_id.as_str(), "ws_replica"]);
    assert_eq!(listed["machine_id"], machine_id);
    assert_eq!(rows[0]["owner_machine_id"], machine_id);
    assert_eq!(
        rows[1]["git_remote"],
        "https://***@github.com/example/replica.git"
    );
    assert!(!listed.to_string().contains("fixture-secret"));
    assert_eq!(
        keys(&rows[0]),
        [
            "base_branch",
            "created_at",
            "id",
            "name",
            "owner_machine_id",
            "status",
            "updated_at"
        ]
    );
    drop(direct);
    assert_registry_unchanged(&workspace, &before, "direct orbit.workspace.list");

    // Federated mux over the local destination: every locally bound row,
    // the invalid checkout reported through its health.
    let mut federated = federated_client(&workspace);
    let listed = federated.call_tool_ok("orbit_workspace_list", json!({}));
    let with_model = federated.call_tool_ok("orbit_workspace_list", json!({ "model": "claude" }));
    assert_eq!(
        listing_without_updated_at(&listed),
        listing_without_updated_at(&with_model),
        "model attribution must not change federated listings"
    );
    let error = federated.call_tool_err("orbit_workspace_list", json!({ "bogus_field": 1 }));
    assert_workspace_list_unknown_field(&error, "federated MCP");
    let rows = array_of(&listed, "workspaces");
    assert_eq!(ids(rows), [owner_id.as_str(), "ws_replica", "ws_gone"]);
    for (row, health) in rows.iter().zip(["active", "active", "invalid"]) {
        assert_eq!(row["checkout_health"], health, "{listed}");
        assert_eq!(row["reachability"], "reachable", "{listed}");
        assert_eq!(row["machine_id"], machine_id, "{listed}");
        assert!(row.get("repo_root").is_none(), "{listed}");
    }
    assert_eq!(
        rows[1]["git_remote"],
        "https://***@github.com/example/replica.git"
    );
    assert_eq!(rows[2]["git_remote"], "<local-path>");
    assert_eq!(rows[2]["status"], "invalid");
    assert!(!listed.to_string().contains("fixture-secret"));
    assert!(!listed.to_string().contains("/private/gone/repo"));
    drop(federated);
    assert_registry_unchanged(&workspace, &before, "federated orbit.workspace.list");

    // A malformed registry is still an error, not an empty list.
    orbit_common::fs::io::atomic_write_text(&workspace.home.join(".orbit/workspaces.json"), "{")
        .expect("corrupt");
    let output = workspace.run(&["workspace", "list", "--json"]);
    assert!(!output.status.success(), "CLI lists a malformed registry");
    let mut direct = workspace.serve();
    let error = direct.call_tool_err("orbit_workspace_list", json!({}));
    assert!(
        error.to_string().contains("malformed JSON"),
        "MCP names the malformed registry: {error}"
    );
}
