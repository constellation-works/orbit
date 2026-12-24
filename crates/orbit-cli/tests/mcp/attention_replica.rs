//! Real replica and owner attention candidates through the federated mux.

use orbit_core::adapter::command::ToolEntryPoint;
use orbit_core::runtime::Run;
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

fn call(runtime: &Run, input: Value, session: &ToolSessionContext) -> Value {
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
                id: owner.base().workspace_id().unwrap(),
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
                id: owner.base().workspace_id().unwrap(),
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
                id: owner.base().workspace_id().unwrap(),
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
        id: alpha_rt.base().workspace_id().unwrap(),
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
        id: beta_rt.base().workspace_id().unwrap(),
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
        &orbit_common::EnvSnapshot::capture(),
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

#[test]
fn federated_attention_preserves_healthy_sibling_when_first_checkout_has_pending_rebind() {
    if crate::isolated_test::run_in_child(
        "attention_replica::federated_attention_preserves_healthy_sibling_when_first_checkout_has_pending_rebind",
    ) {
        return;
    }
    use std::io::{BufRead, BufReader, Write};
    use std::path::Path;
    use std::process::{Command, Stdio};

    struct StdioMcp {
        child: crate::child_guard::ChildGuard,
        stdin: std::process::ChildStdin,
        stdout: BufReader<std::process::ChildStdout>,
        next_id: u64,
    }

    impl StdioMcp {
        fn spawn(
            cwd: &Path,
            home: &Path,
            bin_dir: &Path,
            args: &[&str],
            workspace: Option<&str>,
        ) -> Self {
            Self::spawn_with_client(cwd, home, bin_dir, args, workspace, "attention-rebind-test")
        }

        fn spawn_with_client(
            cwd: &Path,
            home: &Path,
            bin_dir: &Path,
            args: &[&str],
            workspace: Option<&str>,
            client_name: &str,
        ) -> Self {
            let mut cmd = orbit_cmd(cwd, home, bin_dir);
            cmd.args(args)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null());
            let mut child = crate::child_guard::ChildGuard::new(cmd.spawn().expect("spawn mcp"));
            let stdin = child.stdin.take().expect("mcp stdin");
            let stdout = BufReader::new(child.stdout.take().expect("mcp stdout"));
            let mut client = Self {
                child,
                stdin,
                stdout,
                next_id: 0,
            };
            let mut params = json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": { "name": client_name, "version": "1.0.0" }
            });
            if let Some(workspace) = workspace {
                params["_meta"] = json!({ "orbit": { "workspace": workspace } });
            }
            let init = client.request("initialize", params);
            assert!(
                init.get("result").is_some(),
                "initialize must succeed: {init}"
            );
            client.notify("notifications/initialized");
            client
        }

        fn request(&mut self, method: &str, params: Value) -> Value {
            self.next_id += 1;
            let id = self.next_id;
            let msg = json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": method,
                "params": params
            });
            writeln!(self.stdin, "{msg}").expect("write mcp request");
            self.stdin.flush().expect("flush mcp request");
            let mut line = String::new();
            loop {
                line.clear();
                let read = self.stdout.read_line(&mut line).expect("read mcp line");
                assert!(read > 0, "mcp server closed before answering id {id}");
                let parsed: Value = serde_json::from_str(&line).expect("parse mcp response");
                if parsed.get("id").and_then(Value::as_u64) == Some(id) {
                    return parsed;
                }
            }
        }

        fn notify(&mut self, method: &str) {
            let msg = json!({ "jsonrpc": "2.0", "method": method });
            writeln!(self.stdin, "{msg}").expect("write mcp notification");
            self.stdin.flush().expect("flush mcp notification");
        }

        fn call_ok(&mut self, name: &str, arguments: Value) -> Value {
            let resp = self.request(
                "tools/call",
                json!({ "name": name, "arguments": arguments }),
            );
            let result = &resp["result"];
            assert_eq!(result["isError"], false, "{name}: {resp}");
            result["structuredContent"].clone()
        }

        fn call_err(&mut self, name: &str, arguments: Value) -> Value {
            let resp = self.request(
                "tools/call",
                json!({ "name": name, "arguments": arguments }),
            );
            let result = &resp["result"];
            assert_eq!(result["isError"], true, "{name}: {resp}");
            result["structuredContent"].clone()
        }
    }

    impl Drop for StdioMcp {
        fn drop(&mut self) {
            let _ = &self.child;
        }
    }

    fn orbit_cmd(cwd: &Path, home: &Path, bin_dir: &Path) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_orbit"));
        orbit_common::test_env::clear_inherited_authority(|name| {
            cmd.env_remove(name);
        });
        let path_var = std::env::var_os("PATH").unwrap_or_default();
        let mut paths = vec![bin_dir.to_path_buf()];
        paths.extend(std::env::split_paths(&path_var));
        let joined = std::env::join_paths(paths).expect("join PATH");
        cmd.current_dir(cwd)
            .env("PATH", joined)
            .env("HOME", home)
            .env("USERPROFILE", home);
        cmd
    }

    fn run_ok(cwd: &Path, home: &Path, bin_dir: &Path, args: &[&str]) -> std::process::Output {
        let out = orbit_cmd(cwd, home, bin_dir)
            .args(args)
            .output()
            .expect("run orbit");
        assert!(
            out.status.success(),
            "orbit {} failed\nstdout:\n{}\nstderr:\n{}",
            args.join(" "),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        );
        out
    }

    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let home = root.path().join("home");
    let alpha = root.path().join("alpha");
    let beta = root.path().join("beta");
    let bin_dir = home.join("stub-bin");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&bin_dir).unwrap();

    // Plant a codex stub so init seeds the default crew without network/CLI discovery.
    let codex_stub = bin_dir.join("codex");
    std::fs::write(&codex_stub, "#!/bin/sh\nexit 0\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&codex_stub, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    for (repo, name, origin) in [
        (&alpha, "alpha", "https://example.com/alpha.git"),
        (&beta, "beta", "https://example.com/beta.git"),
    ] {
        crate::git_repo::SeededRepo::new(repo)
            .readme(&format!("# {name}\n"))
            .build();
        crate::git_repo::run(repo, &["config", "maintenance.auto", "false"]);
        crate::git_repo::run(repo, &["remote", "add", "origin", origin]);
    }

    run_ok(
        &alpha,
        &home,
        &bin_dir,
        &[
            "init",
            "--non-interactive",
            "--skip-host-prerequisites",
            "--machine-name",
            "rebind-federated-host",
            "--task-prefix",
            "RF",
        ],
    );
    // Register alpha first so it is the first active checkout on the host.
    run_ok(
        &alpha,
        &home,
        &bin_dir,
        &["workspace", "init", "--name", "alpha"],
    );
    run_ok(
        &beta,
        &home,
        &bin_dir,
        &["workspace", "init", "--name", "beta"],
    );
    // Ensure the host store exists for `workspace rebind`.
    run_ok(
        &alpha,
        &home,
        &bin_dir,
        &["tool", "run", "orbit.task.list", "--input", "{}"],
    );
    let friction_out = run_ok(
        &beta,
        &home,
        &bin_dir,
        &[
            "tool",
            "run",
            "orbit.friction",
            "--input",
            r#"{"action":"add","body":"Beta healthy sibling friction","model":"codex"}"#,
        ],
    );
    let friction_json: Value = serde_json::from_slice(&friction_out.stdout).unwrap();
    let friction_id = friction_json["id"].as_str().unwrap().to_string();

    // Start a long-lived federated server and warm its observation cache before
    // the rebind is interrupted, verifying both warm-cache invalidation and fresh open.
    let mut federated = StdioMcp::spawn(
        &home,
        &home,
        &bin_dir,
        &["mcp", "serve", "--mode", "federated"],
        None,
    );
    let listed = federated.call_ok("orbit_workspace_list", json!({}));
    let rows = listed["workspaces"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "{listed}");
    let alpha_row = rows.iter().find(|r| r["name"] == "alpha").unwrap();
    let beta_row = rows.iter().find(|r| r["name"] == "beta").unwrap();
    let alpha_id = alpha_row["id"].as_str().unwrap().to_string();
    let beta_id = beta_row["id"].as_str().unwrap().to_string();
    let alpha_selector = alpha_row["selector"].as_str().unwrap().to_string();
    let beta_selector = beta_row["selector"].as_str().unwrap().to_string();

    let warm = federated.call_ok(
        "orbit_attention",
        json!({"all": true, "kind": "friction_untriaged"}),
    );
    assert_eq!(warm["degraded"], json!([]), "{warm}");
    assert_eq!(warm["items"].as_array().unwrap().len(), 1, "{warm}");

    // Move alpha and interrupt `workspace rebind` after writing the durable decision.
    let moved_alpha = root.path().join("moved-alpha");
    std::fs::rename(&alpha, &moved_alpha).unwrap();
    let global = home.join(".orbit");
    let history_blocker = global.join("workspace-rebinds");
    std::fs::write(&history_blocker, "block archive\n").unwrap();
    let interrupted = orbit_cmd(&home, &home, &bin_dir)
        .args([
            "--workspace",
            "alpha",
            "workspace",
            "rebind",
            "--path",
            &moved_alpha.to_string_lossy(),
            "--json",
        ])
        .output()
        .unwrap();
    assert!(!interrupted.status.success());
    assert!(global.join("workspace-rebind-pending.json").is_file());

    // 1. Federated attention (all, explicit batch with alpha first, and bare)
    // must return beta's item and report degradation scoped to alpha.
    for query in [
        json!({"all": true, "kind": "friction_untriaged"}),
        json!({
            "workspace": [alpha_selector.clone(), beta_selector.clone()],
            "kind": "friction_untriaged",
        }),
        json!({"kind": "friction_untriaged"}),
    ] {
        let response = federated.call_ok("orbit_attention", query.clone());
        assert_eq!(
            response["hosts"][0]["reachability"], "reachable",
            "{query}: {response}"
        );
        let items = response["items"].as_array().unwrap();
        assert_eq!(items.len(), 1, "{query}: {response}");
        assert_eq!(items[0]["workspace"]["id"], beta_id, "{query}: {response}");
        assert_eq!(
            items[0]["workspace"]["selector"], beta_selector,
            "{query}: {response}"
        );
        assert_eq!(
            items[0]["refs"]["friction_id"], friction_id,
            "{query}: {response}"
        );
        let degraded = response["degraded"].as_array().unwrap();
        assert!(
            degraded.iter().any(|entry| {
                entry["scope"] == format!("workspace:{alpha_id}")
                    && entry["code"] == "source_unavailable"
                    && entry["message"]
                        .as_str()
                        .is_some_and(|m| m.contains("interrupted checkout rebind needs recovery"))
            }),
            "{query}: affected checkout must be degraded by workspace scope: {response}"
        );
    }

    // Also test a fresh federated server process (no warm cache) with an explicit
    // batch naming alpha first and with alpha alone (beta must not leak into items).
    let mut fresh_federated = StdioMcp::spawn(
        &home,
        &home,
        &bin_dir,
        &["mcp", "serve", "--mode", "federated"],
        None,
    );
    let batch_response = fresh_federated.call_ok(
        "orbit_attention",
        json!({
            "workspace": [alpha_selector.clone(), beta_selector.clone()],
            "kind": "friction_untriaged",
        }),
    );
    assert_eq!(
        batch_response["items"].as_array().unwrap().len(),
        1,
        "{batch_response}"
    );
    assert_eq!(
        batch_response["items"][0]["workspace"]["id"], beta_id,
        "{batch_response}"
    );
    assert!(
        batch_response["degraded"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| {
                entry["scope"] == format!("workspace:{alpha_id}")
                    && entry["code"] == "source_unavailable"
            }),
        "{batch_response}"
    );

    let alpha_only = fresh_federated.call_ok(
        "orbit_attention",
        json!({"workspace": [alpha_selector.clone()], "kind": "friction_untriaged"}),
    );
    assert_eq!(alpha_only["items"], json!([]), "{alpha_only}");
    assert_eq!(
        alpha_only["hosts"][0]["reachability"], "reachable",
        "{alpha_only}"
    );
    assert!(
        alpha_only["degraded"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| {
                entry["scope"] == format!("workspace:{alpha_id}")
                    && entry["code"] == "source_unavailable"
            }),
        "{alpha_only}"
    );
    drop(fresh_federated);

    // 2. The interrupted rebind still refuses opening the affected checkout,
    // and bound-session / ordinary public selector refusals keep their scope.
    let cli_refused = orbit_cmd(&moved_alpha, &home, &bin_dir)
        .args(["--workspace", "alpha", "task", "list"])
        .output()
        .unwrap();
    assert!(!cli_refused.status.success());
    let cli_stderr = String::from_utf8_lossy(&cli_refused.stderr);
    assert!(
        cli_stderr.contains("interrupted checkout rebind needs recovery"),
        "{cli_stderr}"
    );

    let mut bound_alpha = StdioMcp::spawn(
        &home,
        &home,
        &bin_dir,
        &["mcp", "serve", "--workspace", "alpha"],
        None,
    );
    let bound_alpha_err =
        bound_alpha.call_err("orbit_attention", json!({"kind": "friction_untriaged"}));
    assert_eq!(
        bound_alpha_err["code"], "workspace_error",
        "{bound_alpha_err}"
    );
    assert!(
        bound_alpha_err["message"]
            .as_str()
            .unwrap()
            .contains("interrupted checkout rebind needs recovery"),
        "{bound_alpha_err}"
    );
    drop(bound_alpha);

    let mut bound_beta = StdioMcp::spawn(
        &home,
        &home,
        &bin_dir,
        &["mcp", "serve", "--workspace", "beta"],
        None,
    );
    let beta_ok = bound_beta.call_ok("orbit_attention", json!({"kind": "friction_untriaged"}));
    assert_eq!(beta_ok["items"].as_array().unwrap().len(), 1, "{beta_ok}");
    let all_err = bound_beta.call_err("orbit_attention", json!({"all": true}));
    assert_eq!(all_err["code"], "scope_not_permitted", "{all_err}");
    let cross_err = bound_beta.call_err("orbit_attention", json!({"workspace": alpha_id}));
    assert_eq!(cross_err["code"], "scope_not_permitted", "{cross_err}");
    drop(bound_beta);

    let mut public_unbound = StdioMcp::spawn(&home, &home, &bin_dir, &["mcp", "serve"], None);
    let public_rebind_err =
        public_unbound.call_err("orbit_attention", json!({"workspace": alpha_id}));
    assert_eq!(
        public_rebind_err["code"], "workspace_error",
        "{public_rebind_err}"
    );
    let public_stale_err = public_unbound.call_err(
        "orbit_attention",
        json!({"workspace": ["nonexistent-workspace", beta_id]}),
    );
    assert_eq!(
        public_stale_err["code"], "invalid_input",
        "{public_stale_err}"
    );
    drop(public_unbound);

    // An aggregator candidate_read whose only selector no longer resolves and
    // has no active local fallback reports that selector resolve failure.
    let empty_home = root.path().join("empty-home");
    std::fs::create_dir_all(empty_home.join(".orbit")).unwrap();
    let mut candidate_empty = StdioMcp::spawn_with_client(
        &empty_home,
        &empty_home,
        &bin_dir,
        &["mcp", "serve"],
        None,
        "orbit-federated-mux",
    );
    let candidate_err = candidate_empty.call_err(
        "orbit_attention",
        json!({"workspace": ["ws_missing_candidate"], "candidate_read": true}),
    );
    assert_eq!(candidate_err["code"], "invalid_input", "{candidate_err}");
    let candidate_message = candidate_err["message"].as_str().unwrap_or("");
    assert!(
        candidate_message.contains("ws_missing_candidate"),
        "expected resolve failure naming stale selector, got: {candidate_err}"
    );
    drop(candidate_empty);

    // 3. Recovery restores normal attention reading on both checkouts.
    std::fs::remove_file(&history_blocker).unwrap();
    run_ok(
        &home,
        &home,
        &bin_dir,
        &[
            "--workspace",
            "alpha",
            "workspace",
            "rebind",
            "--path",
            &moved_alpha.to_string_lossy(),
            "--json",
        ],
    );
    let recovered = federated.call_ok(
        "orbit_attention",
        json!({"all": true, "kind": "friction_untriaged"}),
    );
    assert_eq!(recovered["degraded"], json!([]), "{recovered}");
    assert_eq!(
        recovered["items"].as_array().unwrap().len(),
        1,
        "{recovered}"
    );
}
