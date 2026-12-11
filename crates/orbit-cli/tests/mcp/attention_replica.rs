//! Real replica and owner attention candidates through the federated mux.

use orbit_core::adapter::command::ToolEntryPoint;
use orbit_core::runtime::OrbitRuntime;
use orbit_types::tool::{McpCapability, ToolSessionContext};
use serde_json::{Value, json};

const CONFIG: &str =
    "[workflow]\ndefault_crew = \"sol\"\n\n[crews.sol]\nprovider = \"codex\"\nmodel = \"test\"\n";

fn session(capability: McpCapability) -> ToolSessionContext {
    ToolSessionContext {
        effective_capabilities: [capability].into(),
        ..Default::default()
    }
}

fn call(runtime: &OrbitRuntime, input: Value, session: &ToolSessionContext) -> Value {
    orbit_core::adapter::command::execute_tool_command_dispatch_with_session_context(
        runtime,
        "orbit.attention",
        input,
        None,
        None,
        ToolEntryPoint::Mcp,
        session.clone(),
    )
    .unwrap()
    .value
}

#[test]
fn replica_notice_candidates_merge_with_owner_as_all_clear() {
    if crate::isolated_test::run_in_child(
        "attention_replica::replica_notice_candidates_merge_with_owner_as_all_clear",
    ) {
        return;
    }
    use orbit_common::OrbitError;
    use orbit_mcp::McpHost;
    use orbit_mcp::federated::{
        Destination, DestinationProbe, DestinationSnapshot, FederatedMcpHost, RoutedSession,
    };
    use std::sync::Arc;

    #[derive(Clone)]
    struct Probe {
        owner: Value,
        replica: Value,
        workspace: orbit_types::workspace::Workspace,
    }
    struct Route {
        body: Value,
        machine_id: String,
        workspace: orbit_types::workspace::Workspace,
    }
    impl DestinationProbe for Probe {
        fn probe(&self, destination: &Destination) -> Result<DestinationSnapshot, OrbitError> {
            Ok(DestinationSnapshot {
                machine_id: destination.machine_id.clone(),
                workspaces: vec![self.workspace.clone()],
                ..Default::default()
            })
        }
        fn open_route(
            &self,
            destination: &Destination,
        ) -> Result<Box<dyn RoutedSession>, OrbitError> {
            Ok(Box::new(Route {
                body: if destination.machine_id == "hm_owner" {
                    self.owner.clone()
                } else {
                    self.replica.clone()
                },
                machine_id: destination.machine_id.clone(),
                workspace: self.workspace.clone(),
            }))
        }
    }
    impl RoutedSession for Route {
        fn snapshot(&mut self) -> Result<DestinationSnapshot, OrbitError> {
            Ok(DestinationSnapshot {
                machine_id: self.machine_id.clone(),
                workspaces: vec![self.workspace.clone()],
                ..Default::default()
            })
        }
        fn advertised_tools(&mut self) -> Result<Vec<String>, OrbitError> {
            Ok(vec!["orbit_attention".into()])
        }
        fn supports_tool_argument(&mut self, _: &str, _: &str) -> Result<bool, OrbitError> {
            Ok(true)
        }
        fn call_tool(
            &mut self,
            _: &str,
            input: Value,
            _: ToolSessionContext,
        ) -> Result<Value, OrbitError> {
            assert_eq!(input["candidate_read"], true);
            Ok(self.body.clone())
        }
    }

    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("home/.orbit");
    let orbit = root.path().join("repo/.orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&orbit).unwrap();
    std::fs::write(orbit.join("config.toml"), CONFIG).unwrap();
    let owner = orbit_core::composition::from_roots(&global, &orbit).unwrap();
    let replica =
        orbit_core::runtime::with_coordination_write_owner(owner.clone(), Some("hm_owner".into()));
    let operator = session(McpCapability::Operator);
    let mut aggregator = operator.clone();
    aggregator.mcp_client_name = Some("orbit-federated-mux".into());
    let input = json!({"kind":"notice_open", "candidate_read":true});
    let replica_body = call(&replica, input.clone(), &aggregator);
    let direct = call(&replica, json!({"kind":"notice_open"}), &operator);
    assert_eq!(direct["degraded"][0]["kind"], "notice_open", "{direct}");
    assert_eq!(
        direct["degraded"][0]["code"], "source_unavailable",
        "{direct}"
    );
    assert_eq!(replica_body["degraded"], json!([]), "{replica_body}");
    let owner_body = call(&owner, input, &aggregator);
    assert_eq!(owner_body["degraded"], json!([]), "{owner_body}");
    let mux = FederatedMcpHost::new(
        vec![
            Destination::local("hm_replica", "replica"),
            Destination::ssh("owner.example", "hm_owner"),
        ],
        Arc::new(Probe {
            owner: owner_body,
            replica: replica_body,
            workspace: orbit_types::workspace::Workspace {
                id: owner.workspace_id().unwrap(),
                name: "repo".into(),
                retired_names: Vec::new(),
                owner_machine_id: Some("hm_owner".into()),
                git_remote: None,
                ship_mode: None,
                base_branch: "main".into(),
                status: orbit_types::workspace::WorkspaceStatus::Active,
                created_at: chrono::Utc::now(),
                updated_at: chrono::Utc::now(),
            },
        }),
    );
    let merged = mux
        .call_tool(
            "orbit_attention",
            json!({"kind":"notice_open"}),
            ToolSessionContext::default(),
        )
        .unwrap();
    assert_eq!(merged["items"], json!([]), "{merged}");
    assert_eq!(merged["degraded"], json!([]), "{merged}");
    assert!(
        merged["message"]
            .as_str()
            .unwrap()
            .starts_with("Nothing needs attention"),
        "{merged}"
    );

    // Retained friction on the replica checkout: the replica candidate stays
    // silent, a direct replica read names the owner, and the owner+replica
    // merge carries the owner's single item with no stale duplicate.
    let friction =
        orbit_core::adapter::command::execute_tool_command_dispatch_with_session_context(
            &owner,
            "orbit.friction",
            json!({"action": "add", "body": "Retained friction body", "model": "codex"}),
            None,
            None,
            ToolEntryPoint::Mcp,
            operator.clone(),
        )
        .unwrap()
        .value;
    let friction_input = json!({"kind":"friction_untriaged", "candidate_read":true});
    let replica_friction = call(&replica, friction_input.clone(), &aggregator);
    assert_eq!(replica_friction["items"], json!([]), "{replica_friction}");
    assert_eq!(
        replica_friction["degraded"],
        json!([]),
        "{replica_friction}"
    );
    let direct_friction = call(&replica, json!({"kind":"friction_untriaged"}), &operator);
    assert_eq!(
        direct_friction["degraded"][0]["kind"], "friction_untriaged",
        "{direct_friction}"
    );
    assert_eq!(
        direct_friction["degraded"][0]["code"], "source_unavailable",
        "{direct_friction}"
    );
    assert!(
        direct_friction["degraded"][0]["message"]
            .as_str()
            .unwrap()
            .contains("read the workspace owner"),
        "{direct_friction}"
    );
    let owner_friction = call(&owner, friction_input, &aggregator);
    assert_eq!(
        owner_friction["items"].as_array().unwrap().len(),
        1,
        "{owner_friction}"
    );
    let friction_mux = FederatedMcpHost::new(
        vec![
            Destination::local("hm_replica", "replica"),
            Destination::ssh("owner.example", "hm_owner"),
        ],
        Arc::new(Probe {
            owner: owner_friction,
            replica: replica_friction,
            workspace: orbit_types::workspace::Workspace {
                id: owner.workspace_id().unwrap(),
                name: "repo".into(),
                retired_names: Vec::new(),
                owner_machine_id: Some("hm_owner".into()),
                git_remote: None,
                ship_mode: None,
                base_branch: "main".into(),
                status: orbit_types::workspace::WorkspaceStatus::Active,
                created_at: chrono::Utc::now(),
                updated_at: chrono::Utc::now(),
            },
        }),
    );
    let merged_friction = friction_mux
        .call_tool(
            "orbit_attention",
            json!({"kind":"friction_untriaged"}),
            ToolSessionContext::default(),
        )
        .unwrap();
    let merged_items = merged_friction["items"].as_array().unwrap();
    assert_eq!(merged_items.len(), 1, "{merged_friction}");
    assert_eq!(
        merged_items[0]["refs"]["friction_id"], friction["id"],
        "{merged_friction}"
    );
    assert_eq!(merged_friction["degraded"], json!([]), "{merged_friction}");
}

#[test]
fn replica_delivery_stale_base_stays_silent_on_candidate_read() {
    if crate::isolated_test::run_in_child(
        "attention_replica::replica_delivery_stale_base_stays_silent_on_candidate_read",
    ) {
        return;
    }
    use orbit_common::OrbitError;
    use orbit_mcp::McpHost;
    use orbit_mcp::federated::{
        Destination, DestinationProbe, DestinationSnapshot, FederatedMcpHost, RoutedSession,
    };
    use std::sync::Arc;

    #[derive(Clone)]
    struct Probe {
        owner: Value,
        replica: Value,
        workspace: orbit_types::workspace::Workspace,
    }
    struct Route {
        body: Value,
        machine_id: String,
        workspace: orbit_types::workspace::Workspace,
    }
    impl DestinationProbe for Probe {
        fn probe(&self, destination: &Destination) -> Result<DestinationSnapshot, OrbitError> {
            Ok(DestinationSnapshot {
                machine_id: destination.machine_id.clone(),
                workspaces: vec![self.workspace.clone()],
                ..Default::default()
            })
        }
        fn open_route(
            &self,
            destination: &Destination,
        ) -> Result<Box<dyn RoutedSession>, OrbitError> {
            Ok(Box::new(Route {
                body: if destination.machine_id == "hm_owner" {
                    self.owner.clone()
                } else {
                    self.replica.clone()
                },
                machine_id: destination.machine_id.clone(),
                workspace: self.workspace.clone(),
            }))
        }
    }
    impl RoutedSession for Route {
        fn snapshot(&mut self) -> Result<DestinationSnapshot, OrbitError> {
            Ok(DestinationSnapshot {
                machine_id: self.machine_id.clone(),
                workspaces: vec![self.workspace.clone()],
                ..Default::default()
            })
        }
        fn advertised_tools(&mut self) -> Result<Vec<String>, OrbitError> {
            Ok(vec!["orbit_attention".into()])
        }
        fn supports_tool_argument(&mut self, _: &str, _: &str) -> Result<bool, OrbitError> {
            Ok(true)
        }
        fn call_tool(
            &mut self,
            _: &str,
            input: Value,
            _: ToolSessionContext,
        ) -> Result<Value, OrbitError> {
            assert_eq!(input["candidate_read"], true);
            Ok(self.body.clone())
        }
    }

    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("home/.orbit");
    let orbit = root.path().join("repo/.orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&orbit).unwrap();
    std::fs::write(orbit.join("config.toml"), CONFIG).unwrap();
    let owner = orbit_core::composition::from_roots(&global, &orbit).unwrap();
    let replica =
        orbit_core::runtime::with_coordination_write_owner(owner.clone(), Some("hm_owner".into()));
    let operator = session(McpCapability::Operator);
    let mut aggregator = operator.clone();
    aggregator.mcp_client_name = Some("orbit-federated-mux".into());

    let input = json!({"kind": "delivery_stale_base", "candidate_read": true});
    let replica_body = call(&replica, input.clone(), &aggregator);
    assert_eq!(replica_body["items"], json!([]), "{replica_body}");
    assert_eq!(replica_body["degraded"], json!([]), "{replica_body}");

    let direct = call(&replica, json!({"kind": "delivery_stale_base"}), &operator);
    assert_eq!(
        direct["degraded"][0]["kind"], "delivery_stale_base",
        "{direct}"
    );
    assert_eq!(
        direct["degraded"][0]["code"], "source_unavailable",
        "{direct}"
    );
    assert!(
        direct["degraded"][0]["message"]
            .as_str()
            .unwrap()
            .contains("workspace owner"),
        "{direct}"
    );

    let owner_body = call(&owner, input, &aggregator);
    assert_eq!(owner_body["items"], json!([]), "{owner_body}");
    assert_eq!(owner_body["degraded"], json!([]), "{owner_body}");

    let now = chrono::Utc::now();
    let mux = FederatedMcpHost::new(
        vec![
            Destination::local("hm_replica", "replica"),
            Destination::ssh("owner.example", "hm_owner"),
        ],
        Arc::new(Probe {
            owner: owner_body,
            replica: replica_body,
            workspace: orbit_types::workspace::Workspace {
                id: owner.workspace_id().unwrap(),
                name: "repo".into(),
                retired_names: Vec::new(),
                owner_machine_id: Some("hm_owner".into()),
                git_remote: None,
                ship_mode: None,
                base_branch: "main".into(),
                status: orbit_types::workspace::WorkspaceStatus::Active,
                created_at: now,
                updated_at: now,
            },
        }),
    );
    let merged = mux
        .call_tool(
            "orbit_attention",
            json!({"kind": "delivery_stale_base"}),
            ToolSessionContext::default(),
        )
        .unwrap();
    assert_eq!(merged["items"], json!([]), "{merged}");
    assert_eq!(merged["degraded"], json!([]), "{merged}");
    assert!(
        merged["message"]
            .as_str()
            .unwrap()
            .starts_with("Nothing needs attention"),
        "{merged}"
    );
}

#[test]
fn federated_read_with_stale_selector_via_registry_preserves_available_workspace() {
    if crate::isolated_test::run_in_child(
        "attention_replica::federated_read_with_stale_selector_via_registry_preserves_available_workspace",
    ) {
        return;
    }
    use chrono::Utc;
    use orbit_cmd::registry_runtime::RegisteredRuntimeFactory;
    use orbit_common::OrbitError;
    use orbit_core::app::task::{self, TaskAddParams, TaskUpdateParams};
    use orbit_mcp::McpHost;
    use orbit_mcp::federated::{
        Destination, DestinationProbe, DestinationSnapshot, FederatedMcpHost, RoutedSession,
    };
    use orbit_registry::workspace_registry::{
        register_checkout, register_workspace, registry_path_for, save_registry_to,
    };
    use orbit_types::task::TaskStatus;
    use orbit_types::workspace::{
        Workspace, WorkspaceCheckout, WorkspaceCheckoutRole, WorkspaceRegistry, WorkspaceStatus,
    };
    use std::sync::Arc;

    struct LiveRoute {
        core: Arc<orbit_core::Core>,
        snapshot: DestinationSnapshot,
    }
    #[derive(Clone)]
    struct LiveProbe {
        core: Arc<orbit_core::Core>,
        snapshot: DestinationSnapshot,
    }
    impl DestinationProbe for LiveProbe {
        fn probe(&self, _: &Destination) -> Result<DestinationSnapshot, OrbitError> {
            Ok(self.snapshot.clone())
        }
        fn open_route(&self, _: &Destination) -> Result<Box<dyn RoutedSession>, OrbitError> {
            Ok(Box::new(LiveRoute {
                core: Arc::clone(&self.core),
                snapshot: self.snapshot.clone(),
            }))
        }
    }
    impl RoutedSession for LiveRoute {
        fn snapshot(&mut self) -> Result<DestinationSnapshot, OrbitError> {
            Ok(self.snapshot.clone())
        }
        fn advertised_tools(&mut self) -> Result<Vec<String>, OrbitError> {
            Ok(vec!["orbit_attention".into()])
        }
        fn supports_tool_argument(&mut self, name: &str, arg: &str) -> Result<bool, OrbitError> {
            Ok(name == "orbit.attention" && arg == "candidate_read")
        }
        fn call_tool(
            &mut self,
            name: &str,
            arguments: Value,
            session_context: ToolSessionContext,
        ) -> Result<Value, OrbitError> {
            orbit_core::app::tool::exec(
                &self.core,
                orbit_core::app::tool::Command::Run {
                    name: name.to_string(),
                    input: arguments,
                    agent: None,
                    model: None,
                    entry_point: ToolEntryPoint::Mcp,
                    session: session_context,
                },
            )?
            .into_value()
        }
    }

    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("home/.orbit");
    let alpha_repo = root.path().join("alpha");
    let beta_repo = root.path().join("beta");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(alpha_repo.join(".orbit")).unwrap();
    std::fs::create_dir_all(beta_repo.join(".orbit")).unwrap();
    std::fs::write(
        global.join("config.toml"),
        "[machine]\nid = \"hm_owner\"\nname = \"owner\"\ntask_prefix = \"ORB\"\n",
    )
    .unwrap();
    std::fs::write(alpha_repo.join(".orbit/config.toml"), CONFIG).unwrap();
    std::fs::write(beta_repo.join(".orbit/config.toml"), CONFIG).unwrap();

    let alpha_rt =
        orbit_core::composition::from_roots(&global, &alpha_repo.join(".orbit")).unwrap();
    let beta_rt = orbit_core::composition::from_roots(&global, &beta_repo.join(".orbit")).unwrap();
    let proposal = task::add_task(
        &alpha_rt,
        TaskAddParams {
            title: "Alpha warning".into(),
            status: Some(TaskStatus::Proposed),
            ..Default::default()
        },
    )
    .unwrap();
    task::update_task_as_human(
        &alpha_rt,
        &proposal.id,
        TaskUpdateParams {
            comment: Some(format!(
                "operation_id={}\n{}",
                "a".repeat(64),
                json!({"assessment": {"contract_conflicts": [{
                    "criterion": 1, "evidence": "Conflicting requirement"
                }]}}),
            )),
            ..Default::default()
        },
        "task-pilot".into(),
    )
    .unwrap();

    let now = Utc::now();
    let ws_alpha = Workspace {
        id: alpha_rt.workspace_id().unwrap(),
        name: "alpha".into(),
        retired_names: Vec::new(),
        owner_machine_id: Some("hm_owner".into()),
        git_remote: None,
        ship_mode: None,
        base_branch: "main".into(),
        status: WorkspaceStatus::Active,
        created_at: now,
        updated_at: now,
    };
    let ws_beta = Workspace {
        id: beta_rt.workspace_id().unwrap(),
        name: "beta".into(),
        retired_names: Vec::new(),
        owner_machine_id: Some("hm_owner".into()),
        git_remote: None,
        ship_mode: None,
        base_branch: "main".into(),
        status: WorkspaceStatus::Active,
        created_at: now,
        updated_at: now,
    };
    let checkout_alpha = WorkspaceCheckout {
        workspace_id: ws_alpha.id.clone(),
        repo_root: alpha_repo.clone(),
        orbit_dir: alpha_repo.join(".orbit"),
        role: Some(WorkspaceCheckoutRole::Owner),
        owner_machine_id: None,
        path_overrides: Vec::new(),
    };
    let checkout_beta = WorkspaceCheckout {
        workspace_id: ws_beta.id.clone(),
        repo_root: beta_repo.clone(),
        orbit_dir: beta_repo.join(".orbit"),
        role: Some(WorkspaceCheckoutRole::Owner),
        owner_machine_id: None,
        path_overrides: Vec::new(),
    };

    // Register only alpha in workspaces.json after discovery listed both,
    // simulating beta being retired between discovery and the candidate read.
    let mut registry = WorkspaceRegistry::default();
    register_workspace(&mut registry, ws_alpha.clone()).unwrap();
    register_checkout(&mut registry, checkout_alpha.clone()).unwrap();
    save_registry_to(&registry, &registry_path_for(&global)).unwrap();

    let core = RegisteredRuntimeFactory::open_registered_checkout_observational_core(
        &global,
        &ws_alpha,
        &checkout_alpha,
    )
    .unwrap();
    let core = Arc::new(core);
    let _ = checkout_beta;

    for listed in [
        vec![ws_alpha.clone(), ws_beta.clone()],
        vec![ws_beta.clone(), ws_alpha.clone()],
    ] {
        let snapshot = DestinationSnapshot {
            machine_id: "hm_owner".into(),
            workspaces: listed,
            ..Default::default()
        };
        let mux = FederatedMcpHost::new(
            vec![Destination::local("hm_owner", "owner")],
            Arc::new(LiveProbe {
                core: Arc::clone(&core),
                snapshot,
            }),
        );
        let merged = mux
            .call_tool(
                "orbit_attention",
                json!({"all": true, "kind": "pilot_warning"}),
                session(McpCapability::Operator),
            )
            .unwrap();
        let items = merged["items"].as_array().unwrap();
        assert_eq!(items.len(), 1, "{merged}");
        assert_eq!(items[0]["refs"]["task_id"], proposal.id, "{merged}");
        assert_eq!(
            items[0]["workspace"]["id"], ws_alpha.id,
            "available workspace warning must survive stale sibling: {merged}"
        );
        let degraded = merged["degraded"].as_array().unwrap();
        assert!(
            degraded.iter().any(|entry| {
                entry["scope"] == format!("workspace:{}", ws_beta.id)
                    && entry["code"] == "source_unavailable"
            }),
            "retired sibling must be diagnosed as source_unavailable: {merged}"
        );
    }
}
