//! `GET /api/workspaces/<id>/replica-readiness` [ORB-30350]: a replica
//! checkout answers its eight rows in order, the same report as
//! `orbit workspace readiness --json`, and an owner checkout is refused with
//! a typed refusal naming its role.
//!
//! Both answers come from a cold runtime cache and change no durable state
//! (STD-01 §R31) [ORB-30556]: the refusal opens nothing, and the report reads
//! through a write-free open.

use chrono::Utc;
use orbit_core::test_support::fixture_store;
use orbit_types::workspace::{
    Workspace, WorkspaceCheckout, WorkspaceCheckoutRole, WorkspaceRegistry, WorkspaceStatus,
};
use reqwest::StatusCode;
#[cfg(unix)]
use serde_json::json;
use std::collections::BTreeMap;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::time::{Duration, Instant};

use super::support::{isolated, json_ok, spawn_server};

const OWNER_MACHINE: &str = "hm_fixture_remote";

/// A reachable owner answers discovery and the first drain probe. It holds
/// the fingerprint exchange past Fleet's deadline, then answers so a
/// baseline run can finish and reap the stub too.
#[cfg(unix)]
fn stalled_owner(root: &Path, global: &Path) -> std::ffi::OsString {
    use orbit_core::app::host::{local_binary_version, local_protocol_fingerprint};

    std::fs::write(
        global.join("hosts.toml"),
        format!(
            "schema_version = 1\n[[hosts]]\nname = \"owner\"\nmachine_id = \"{OWNER_MACHINE}\"\n\
             ssh = \"fixture-owner\"\ntask_prefix = \"OWN\"\n"
        ),
    )
    .unwrap();
    let bin = root.join("bin");
    std::fs::create_dir(&bin).unwrap();
    let ssh = bin.join("ssh");
    std::fs::write(&ssh, include_str!("readiness_owner_ssh.py")).unwrap();
    std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::write(
        bin.join("owner.json"),
        json!({
            "machine_id": OWNER_MACHINE,
            "task_prefix": "OWN",
            "binary_version": local_binary_version(),
            "protocol_fingerprint": local_protocol_fingerprint(),
            "workspaces": [workspace("replica", Some(OWNER_MACHINE))],
        })
        .to_string(),
    )
    .unwrap();
    std::env::join_paths(
        std::iter::once(bin).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap()
}

fn checkout(base: &Path, id: &str) -> PathBuf {
    let repo_root = base.join(id);
    let orbit_dir = repo_root.join(".orbit");
    std::fs::create_dir_all(&orbit_dir).expect("create .orbit");
    std::fs::write(orbit_dir.join("config.toml"), "").expect("write config");
    std::fs::write(
        orbit_dir.join("config.yaml"),
        format!("schema_version: 1\nworkspace_id: ws_{id}\n"),
    )
    .expect("write workspace identity");
    repo_root
}

/// Every durable entry under `path`: a directory maps to `None`, a file to
/// its bytes. Process bookkeeping is left out: logs, the host telemetry
/// cache, the generation registration, SQLite's regenerable `-shm`
/// wal-index, an empty `-wal` (no committed frame) and an empty lock file.
fn tree(path: &Path, state: &mut BTreeMap<PathBuf, Option<Vec<u8>>>) {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return;
    };
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let bookkeeping = name.starts_with(".generation")
        || name.ends_with("-shm")
        || (meta.is_file()
            && meta.len() == 0
            && (name.ends_with("-wal") || name.ends_with(".lock")))
        || (meta.is_dir() && (name == "cache" || name == "logs"));
    if bookkeeping {
        return;
    }
    if meta.is_dir() {
        state.insert(path.to_path_buf(), None);
        let mut entries = std::fs::read_dir(path)
            .expect("read dir")
            .map(|entry| entry.expect("dir entry").path())
            .collect::<Vec<_>>();
        entries.sort();
        for entry in entries {
            tree(&entry, state);
        }
    } else {
        state.insert(
            path.to_path_buf(),
            Some(std::fs::read(path).unwrap_or_default()),
        );
    }
}

fn state(roots: &[&Path]) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    let mut state = BTreeMap::new();
    for root in roots {
        tree(root, &mut state);
    }
    state
}

/// The paths whose presence or bytes differ between `before` and `after`.
fn changed(
    before: &BTreeMap<PathBuf, Option<Vec<u8>>>,
    after: &BTreeMap<PathBuf, Option<Vec<u8>>>,
) -> Vec<PathBuf> {
    before
        .keys()
        .chain(after.keys())
        .filter(|path| before.get(*path) != after.get(*path))
        .cloned()
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect()
}

fn workspace(id: &str, owner: Option<&str>) -> Workspace {
    let now = Utc::now();
    Workspace {
        id: format!("ws_{id}"),
        name: id.to_string(),
        retired_names: Vec::new(),
        owner_machine_id: owner.map(str::to_string),
        git_remote: None,
        ship_mode: Some("local".to_string()),
        base_branch: "main".to_string(),
        status: WorkspaceStatus::Active,
        created_at: now,
        updated_at: now,
    }
}

#[test]
fn replica_readiness_answers_a_replica_and_refuses_an_owner_with_its_role() {
    isolated(
        "replica_report::replica_readiness_answers_a_replica_and_refuses_an_owner_with_its_role",
        || {
            let tmp = tempfile::tempdir().expect("tempdir");
            let global = tmp.path().join("global");
            std::fs::create_dir_all(&global).unwrap();
            // A replica role validates against this host's own machine id.
            std::fs::write(
                global.join("config.toml"),
                "[machine]\nid = \"hm_0000000000000001\"\nname = \"readiness-host\"\ntask_prefix = \"RDY\"\n",
            )
            .unwrap();
            let owner_repo = checkout(tmp.path(), "fixture");
            let replica_repo = checkout(tmp.path(), "replica");
            let mut registry = WorkspaceRegistry::default();
            registry.workspaces.push(workspace("fixture", None));
            registry
                .workspaces
                .push(workspace("replica", Some(OWNER_MACHINE)));
            registry.checkouts.push(WorkspaceCheckout::owner(
                "ws_fixture".to_string(),
                owner_repo.clone(),
                owner_repo.join(".orbit"),
            ));
            let mut replica = WorkspaceCheckout::owner(
                "ws_replica".to_string(),
                replica_repo.clone(),
                replica_repo.join(".orbit"),
            );
            replica.role = Some(WorkspaceCheckoutRole::Replica);
            replica.owner_machine_id = Some(OWNER_MACHINE.to_string());
            registry.checkouts.push(replica.clone());
            orbit_registry::workspace_registry::save_registry_to(
                &registry,
                &global.join("workspaces.json"),
            )
            .expect("save registry");
            // The report reads an initialized host: an observation never
            // creates the host audit store or the task registry (see the
            // missing-store test below), so this fixture creates both before
            // the dashboard starts.
            drop(
                fixture_store::Store::open(&global.join("orbit.db"))
                    .expect("initialize the host audit store"),
            );
            drop(
                fixture_store::maintenance::task_registry::TaskRegistryStore::open(
                    &fixture_store::maintenance::task_registry::task_registry_path(&global),
                )
                .expect("initialize the task registry"),
            );
            // The report reads an initialized replica: create its stores with
            // the explicit writable open, before the dashboard starts. The
            // owner checkout stays uninitialized.
            drop(
                orbit_cmd::test_support::open_registered_checkout(
                    &global,
                    &registry.workspaces[1],
                    &replica,
                )
                .expect("initialize the replica's stores"),
            );
            #[cfg(unix)]
            let path = stalled_owner(tmp.path(), &global);
            let server = spawn_server(
                tmp.path(),
                false,
                false,
                false,
                &tmp.path().join("process.log"),
                None,
                &[
                    #[cfg(unix)]
                    ("PATH", &path),
                ],
            );

            // Every runtime cache entry is cold: no request has opened a
            // workspace yet.
            let roots = [
                global.as_path(),
                &owner_repo.join(".orbit"),
                &replica_repo.join(".orbit"),
            ];
            let before = state(&roots);

            let refused = server.get("/api/workspaces/ws_fixture/replica-readiness");
            let status = refused.status();
            let body: serde_json::Value = refused.json().unwrap();
            assert_eq!(status, StatusCode::CONFLICT, "{body}");
            assert_eq!(body["code"], "not_replica_checkout", "{body}");
            assert_eq!(body["role"], "owner", "{body}");

            #[cfg(unix)]
            let started = Instant::now();
            let report = json_ok(server.get("/api/workspaces/ws_replica/replica-readiness"));
            #[cfg(unix)]
            {
                let elapsed = started.elapsed();
                // The stub creates this file only on the second probe and
                // holds its lock throughout the stall.
                let stall = std::fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(tmp.path().join("bin/stalled.lock"))
                    .unwrap_or_else(|error| panic!("the owner never stalled: {error}: {report:#}"));
                assert!(
                    elapsed < Duration::from_secs(30),
                    "the report took {elapsed:?}, past Fleet's 30s deadline: {report:#}"
                );
                assert!(
                    stall.try_lock().is_ok(),
                    "the SSH process still holds the stall open after the response"
                );
            }
            let names = report["rows"]
                .as_array()
                .expect("rows")
                .iter()
                .map(|row| row["name"].as_str().unwrap())
                .collect::<Vec<_>>();
            assert_eq!(
                names,
                [
                    "registered",
                    "owner-host",
                    "owner-probe",
                    "forge",
                    "providers",
                    "clock",
                    "pull",
                    "drain"
                ],
                "{report:#}"
            );
            let cache = global.join("cache");
            let history = cache.join("host-resource-pressure.json");
            let lock = cache.join(".host-resource-pressure.json.lock");
            assert_eq!(report["rows"][7]["message"], "no pull window is live");
            assert!(
                !history.exists(),
                "cold GET must not create pressure history"
            );
            assert!(!lock.exists(), "cold GET must not acquire the history lock");
            assert_eq!(report["owner_machine_id"], OWNER_MACHINE);
            assert_eq!(report["rows"][0]["state"], "pass", "{report:#}");
            #[cfg(unix)]
            {
                assert_eq!(report["rows"][1]["state"], "pass", "{report:#}");
                let owner_probe = &report["rows"][2];
                assert_eq!(owner_probe["state"], "fail", "{owner_probe:#}");
                assert!(
                    owner_probe["message"]
                        .as_str()
                        .unwrap()
                        .contains("timed out"),
                    "{owner_probe:#}"
                );
                assert_eq!(
                    owner_probe["fix"],
                    format!("orbit host show {OWNER_MACHINE}"),
                    "{owner_probe:#}"
                );
            }
            for row in report["rows"].as_array().unwrap() {
                assert!(
                    ["pass", "warn", "fail", "skipped"].contains(&row["state"].as_str().unwrap()),
                    "{row}"
                );
                assert!(row["message"].is_string(), "{row}");
            }
            assert_eq!(
                changed(&before, &state(&roots)),
                Vec::<PathBuf>::new(),
                "a cold-cache refusal and report leave durable state as found"
            );
            std::fs::create_dir_all(&cache).unwrap();
            std::fs::write(&history, b"existing pressure history").unwrap();
            let warm = json_ok(server.get("/api/workspaces/ws_replica/replica-readiness"));
            assert_eq!(warm["rows"][7]["message"], "no pull window is live");
            assert_eq!(
                std::fs::read(&history).unwrap(),
                b"existing pressure history"
            );
            assert!(!lock.exists(), "warm GET must not acquire the history lock");
        },
    );
}

/// A registered replica whose host audit database was never created is
/// refused with the store and the setup step, on a cold runtime cache, and the
/// refusal creates nothing: absence is named, not left as SQLite's bare
/// "unable to open database file".
#[test]
fn replica_readiness_names_a_missing_store_and_creates_nothing() {
    isolated(
        "replica_report::replica_readiness_names_a_missing_store_and_creates_nothing",
        || {
            let tmp = tempfile::tempdir().expect("tempdir");
            let global = tmp.path().join("global");
            std::fs::create_dir_all(&global).unwrap();
            std::fs::write(
                global.join("config.toml"),
                "[machine]\nid = \"hm_0000000000000001\"\nname = \"readiness-host\"\ntask_prefix = \"RDY\"\n",
            )
            .unwrap();
            let replica_repo = checkout(tmp.path(), "replica");
            let mut registry = WorkspaceRegistry::default();
            registry
                .workspaces
                .push(workspace("replica", Some(OWNER_MACHINE)));
            let mut replica = WorkspaceCheckout::owner(
                "ws_replica".to_string(),
                replica_repo.clone(),
                replica_repo.join(".orbit"),
            );
            replica.role = Some(WorkspaceCheckoutRole::Replica);
            replica.owner_machine_id = Some(OWNER_MACHINE.to_string());
            registry.checkouts.push(replica.clone());
            orbit_registry::workspace_registry::save_registry_to(
                &registry,
                &global.join("workspaces.json"),
            )
            .expect("save registry");
            // Only the host audit database is missing here: the replica's own
            // stores are created with the explicit writable open before the
            // dashboard starts, as in the sibling test, so the refusal reaches
            // the host store instead of an uninitialized replica's policy read.
            drop(
                orbit_cmd::test_support::open_registered_checkout(
                    &global,
                    &registry.workspaces[0],
                    &replica,
                )
                .expect("initialize the replica's stores"),
            );
            let server = spawn_server(
                tmp.path(),
                false,
                false,
                false,
                &tmp.path().join("process.log"),
                None,
                &[],
            );
            let roots = [global.as_path(), &replica_repo.join(".orbit")];
            let before = state(&roots);

            let refused = server.get("/api/workspaces/ws_replica/replica-readiness");
            let status = refused.status();
            let body = refused.text().unwrap();
            assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
            assert!(body.contains("host audit database"), "{body}");
            assert!(body.contains("does not exist"), "{body}");
            assert!(body.contains("orbit task list"), "{body}");
            assert!(
                !body.contains("unable to open database file"),
                "the refusal names the store, not SQLite's bare text: {body}"
            );
            assert!(
                !global.join("orbit.db").exists(),
                "the refusal leaves the missing store absent"
            );
            assert_eq!(
                changed(&before, &state(&roots)),
                Vec::<PathBuf>::new(),
                "a refused cold-cache GET leaves durable state as found"
            );
        },
    );
}

/// A target that no longer serves the workspace refuses with a typed code:
/// `unknown_workspace` for an ID it does not register, `workspace_unavailable`
/// for a replica whose checkout path is gone. Fleet reads those codes to
/// withhold the pull command and Start, and a 404 without one stays a route
/// this build does not serve.
#[test]
fn replica_readiness_types_an_unknown_and_an_inactive_workspace() {
    isolated(
        "replica_report::replica_readiness_types_an_unknown_and_an_inactive_workspace",
        || {
            let tmp = tempfile::tempdir().expect("tempdir");
            let global = tmp.path().join("global");
            std::fs::create_dir_all(&global).unwrap();
            std::fs::write(
                global.join("config.toml"),
                "[machine]\nid = \"hm_0000000000000001\"\nname = \"readiness-host\"\ntask_prefix = \"RDY\"\n",
            )
            .unwrap();
            let gone = tmp.path().join("gone");
            let mut registry = WorkspaceRegistry::default();
            registry
                .workspaces
                .push(workspace("gone", Some(OWNER_MACHINE)));
            let mut replica =
                WorkspaceCheckout::owner("ws_gone".to_string(), gone.clone(), gone.join(".orbit"));
            replica.role = Some(WorkspaceCheckoutRole::Replica);
            replica.owner_machine_id = Some(OWNER_MACHINE.to_string());
            registry.checkouts.push(replica);
            orbit_registry::workspace_registry::save_registry_to(
                &registry,
                &global.join("workspaces.json"),
            )
            .expect("save registry");
            let server = spawn_server(
                tmp.path(),
                false,
                false,
                false,
                &tmp.path().join("process.log"),
                None,
                &[],
            );

            for (id, status, code) in [
                ("ws_missing", StatusCode::NOT_FOUND, "unknown_workspace"),
                ("ws_gone", StatusCode::BAD_REQUEST, "workspace_unavailable"),
            ] {
                let refused = server.get(&format!("/api/workspaces/{id}/replica-readiness"));
                assert_eq!(refused.status(), status, "{id}");
                let body: serde_json::Value = refused.json().unwrap();
                assert_eq!(body["code"], code, "{id}: {body}");
                assert!(
                    body["error"].as_str().is_some_and(|text| !text.is_empty()),
                    "{body}"
                );
            }
        },
    );
}
