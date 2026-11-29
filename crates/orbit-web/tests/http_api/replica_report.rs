//! `GET /api/workspaces/<id>/replica-readiness` [ORB-30350]: a replica
//! checkout answers its eight rows in order, the same report as
//! `orbit workspace readiness --json`, and an owner checkout is refused with
//! a typed refusal naming its role.

use chrono::Utc;
use orbit_types::workspace::{
    Workspace, WorkspaceCheckout, WorkspaceCheckoutRole, WorkspaceRegistry, WorkspaceStatus,
};
use reqwest::StatusCode;
use std::path::{Path, PathBuf};

use super::support::{isolated, json_ok, spawn_server};

const OWNER_MACHINE: &str = "hm_fixture_remote";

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

fn workspace(id: &str, owner: Option<&str>) -> Workspace {
    let now = Utc::now();
    Workspace {
        id: id.to_string(),
        name: id.to_string(),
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
                "fixture".to_string(),
                owner_repo.clone(),
                owner_repo.join(".orbit"),
            ));
            let mut replica = WorkspaceCheckout::owner(
                "replica".to_string(),
                replica_repo.clone(),
                replica_repo.join(".orbit"),
            );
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

            let refused = server.get("/api/workspaces/fixture/replica-readiness");
            let status = refused.status();
            let body: serde_json::Value = refused.json().unwrap();
            assert_eq!(status, StatusCode::CONFLICT, "{body}");
            assert_eq!(body["code"], "not_replica_checkout", "{body}");
            assert_eq!(body["role"], "owner", "{body}");

            let report = json_ok(server.get("/api/workspaces/replica/replica-readiness"));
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
            assert_eq!(report["owner_machine_id"], OWNER_MACHINE);
            assert_eq!(report["rows"][0]["state"], "pass", "{report:#}");
            for row in report["rows"].as_array().unwrap() {
                assert!(
                    ["pass", "warn", "fail", "skipped"].contains(&row["state"].as_str().unwrap()),
                    "{row}"
                );
                assert!(row["message"].is_string(), "{row}");
            }
        },
    );
}
