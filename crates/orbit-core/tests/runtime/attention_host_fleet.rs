//! One attention read over every workspace a host lists. The busiest host
//! lists 16, and each one's read cost about three seconds there; read one
//! after another they outran the federated fan-out's 20-second budget, which
//! then named the workspaces it never reached [ORB-35142].

use orbit_common::OrbitError;
use orbit_core::app::task::{self, TaskAddParams, TaskUpdateParams};
use orbit_core::runtime::OrbitRuntime;
use orbit_core::runtime::workspace::catalog::{
    FederatedWorkspaceTarget, WorkspaceCatalog, WorkspaceScope,
};
use orbit_types::task::TaskStatus;
use orbit_types::tool::{AttentionHealthCheck, McpCapability, ToolSessionContext};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

const CONFIG: &str =
    "[workflow]\ndefault_crew = \"sol\"\n\n[crews.sol]\nprovider = \"codex\"\nmodel = \"test\"\n";

/// Workspaces the busiest host lists.
const FLEET: usize = 16;

/// What one workspace's attention read cost on that host, measured live.
const MEASURED_READ_COST: Duration = Duration::from_secs(3);

/// A host's registered workspaces, each opening onto the fixture's store and
/// charging the measured read cost while `cost_ms` is set.
struct HostFleet {
    targets: Vec<FederatedWorkspaceTarget>,
    runtime: OrbitRuntime,
    cost_ms: AtomicU64,
}

impl WorkspaceCatalog for HostFleet {
    fn attention_doctor_checks(
        &self,
        _runtime: &orbit_runtime::RuntimeKernel,
    ) -> Result<Option<Vec<AttentionHealthCheck>>, OrbitError> {
        Ok(Some(vec![AttentionHealthCheck {
            check: "fixture".into(),
            status: "warning".into(),
            message: "every workspace on this host warns".into(),
            remediation: None,
        }]))
    }

    fn resolve_scope(
        &self,
        scope: &WorkspaceScope,
    ) -> Result<Vec<FederatedWorkspaceTarget>, OrbitError> {
        Ok(match scope {
            WorkspaceScope::Selectors(selectors) => self
                .targets
                .iter()
                .filter(|target| selectors.contains(&target.workspace_id))
                .cloned()
                .collect(),
            _ => self.targets.clone(),
        })
    }

    fn open(
        &self,
        _target: &FederatedWorkspaceTarget,
    ) -> Result<orbit_runtime::RuntimeKernel, OrbitError> {
        std::thread::sleep(Duration::from_millis(self.cost_ms.load(Ordering::Relaxed)));
        Ok(orbit_core::runtime::into_kernel(self.runtime.clone()))
    }
}

fn attention(runtime: &OrbitRuntime, input: Value) -> Value {
    let session = ToolSessionContext {
        effective_capabilities: [McpCapability::Operator].into(),
        ..Default::default()
    };
    orbit_core::adapter::command::execute_tool_command_dispatch_with_session_context(
        runtime,
        "orbit.attention",
        input,
        None,
        None,
        orbit_core::adapter::command::ToolEntryPoint::Mcp,
        session,
    )
    .map(|outcome| outcome.value)
    .unwrap_or_else(|error| panic!("attention call failed: {error}"))
}

/// Each item as `(id, fingerprint)`.
fn items(response: &Value) -> BTreeSet<(String, String)> {
    response["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| {
            (
                item["id"].as_str().unwrap().to_string(),
                item["fingerprint"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

#[test]
fn a_host_fleet_reads_within_the_budget_and_matches_each_workspace_alone() {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("home/.orbit");
    let orbit = root.path().join("repo/.orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&orbit).unwrap();
    std::fs::write(orbit.join("config.toml"), CONFIG).unwrap();
    let home = orbit_core::composition::from_roots(&global, &orbit).unwrap();
    // A proposal the pilot flagged: one task-level item per workspace read.
    let proposal = task::add_task(
        &home,
        TaskAddParams {
            title: "Proposed warning".into(),
            status: Some(TaskStatus::Proposed),
            ..Default::default()
        },
    )
    .unwrap();
    task::update_task_as_human(
        &home,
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
    let catalog = Arc::new(HostFleet {
        targets: (0..FLEET)
            .map(|index| FederatedWorkspaceTarget {
                workspace_id: format!("ws_fleet_{index:02}"),
                name: format!("fleet-{index:02}"),
                repo_root: root.path().join("repo"),
            })
            .collect(),
        runtime: home.clone(),
        cost_ms: AtomicU64::new(MEASURED_READ_COST.as_millis() as u64),
    });
    let runtime = orbit_core::runtime::with_workspace_catalog(home, catalog.clone());

    let started = Instant::now();
    let fleet = attention(&runtime, json!({"all": true, "limit": 500}));
    let elapsed = started.elapsed();

    catalog.cost_ms.store(0, Ordering::Relaxed);
    let mut alone = BTreeSet::new();
    for target in &catalog.targets {
        alone.extend(items(&attention(
            &runtime,
            json!({"workspace": [target.workspace_id], "limit": 500}),
        )));
    }

    assert!(
        elapsed < Duration::from_secs(5),
        "{FLEET} workspaces at {MEASURED_READ_COST:?} each took {elapsed:?}"
    );
    assert_eq!(
        fleet["filters"]["workspace"].as_array().unwrap().len(),
        FLEET,
        "every workspace was read: {fleet}"
    );
    assert!(
        alone.len() >= 2 * FLEET,
        "each workspace contributes its host health and its task: {alone:?}"
    );
    assert_eq!(
        items(&fleet),
        alone,
        "the fleet read returns what each workspace returns alone"
    );
}
