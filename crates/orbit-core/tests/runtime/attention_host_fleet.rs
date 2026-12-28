//! One attention read over every workspace a host lists. The busiest host
//! lists 16, and each one's read cost about three seconds there; read one
//! after another they outran the federated fan-out's 20-second budget, which
//! then named the workspaces it never reached [ORB-35142].

use orbit_common::OrbitError;
use orbit_core::app::task::{self, TaskAddParams, TaskUpdateParams};
use orbit_core::runtime::Run;
use orbit_core::runtime::workspace::catalog::{
    FederatedWorkspaceTarget, WorkspaceCatalog, WorkspaceScope,
};
use orbit_types::task::TaskStatus;
use orbit_types::tool::{AttentionHealthCheck, McpCapability, ToolSessionContext};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

const CONFIG: &str =
    "[workflow]\ndefault_crew = \"sol\"\n\n[crews.sol]\nprovider = \"codex\"\nmodel = \"test\"\n";

/// Workspaces the busiest host lists.
const FLEET: usize = 16;

/// What one workspace's attention read cost on that host, measured live.
const MEASURED_READ_COST: Duration = Duration::from_secs(3);

pub(crate) type Gate = Arc<(Mutex<bool>, Condvar)>;

pub(crate) struct StalledWorkspace {
    pub(crate) selector: String,
    pub(crate) gate: Gate,
}

/// A host's registered workspaces, each opening onto the fixture's store and
/// charging the measured read cost while `cost_ms` is set.
pub(crate) struct HostFleet {
    pub(crate) targets: Vec<FederatedWorkspaceTarget>,
    pub(crate) runtime: Run,
    pub(crate) cost_ms: AtomicU64,
    pub(crate) stalled: Option<StalledWorkspace>,
    /// Holds the host health source, after the workspace has opened.
    pub(crate) stalled_doctor: Option<Gate>,
    pub(crate) fail_selector: Option<String>,
    /// Workspace opens so far: one per workspace each read reaches.
    pub(crate) opens: AtomicU64,
}

impl WorkspaceCatalog for HostFleet {
    fn attention_doctor_checks(
        &self,
        _runtime: &orbit_runtime::Stored,
    ) -> Result<Option<Vec<AttentionHealthCheck>>, OrbitError> {
        if let Some(gate) = &self.stalled_doctor {
            wait_for_release(gate);
        }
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
        match scope {
            WorkspaceScope::Selectors(selectors) => {
                if let Some(missing) = &self.fail_selector
                    && selectors.iter().any(|selector| selector == missing)
                {
                    return Err(OrbitError::unknown_workspace_selector(missing));
                }
                Ok(self
                    .targets
                    .iter()
                    .filter(|target| selectors.contains(&target.workspace_id))
                    .cloned()
                    .collect())
            }
            _ => Ok(self.targets.clone()),
        }
    }

    fn open(&self, target: &FederatedWorkspaceTarget) -> Result<orbit_runtime::Stored, OrbitError> {
        if let Some(stalled) = &self.stalled
            && target.workspace_id == stalled.selector
        {
            wait_for_release(&stalled.gate);
        }
        self.opens.fetch_add(1, Ordering::Relaxed);
        std::thread::sleep(Duration::from_millis(self.cost_ms.load(Ordering::Relaxed)));
        Ok(self.runtime.stored().clone())
    }
}

fn wait_for_release(gate: &Gate) {
    let (lock, cvar) = &**gate;
    let mut released = lock.lock().unwrap();
    while !*released {
        released = cvar.wait(released).unwrap();
    }
}

fn attention(runtime: &Run, input: Value) -> Value {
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
        stalled: None,
        stalled_doctor: None,
        fail_selector: None,
        opens: AtomicU64::new(0),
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

pub(crate) fn setup_flagged_home() -> (tempfile::TempDir, Run) {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("home/.orbit");
    let orbit = root.path().join("repo/.orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&orbit).unwrap();
    std::fs::write(orbit.join("config.toml"), CONFIG).unwrap();
    let home = orbit_core::composition::from_roots(&global, &orbit).unwrap();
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
    (root, home)
}

#[test]
fn a_stalled_workspace_in_a_batch_preserves_completed_items_and_degrades() {
    let (root, home) = setup_flagged_home();
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let catalog = Arc::new(HostFleet {
        targets: vec![
            FederatedWorkspaceTarget {
                workspace_id: "ws_fast".into(),
                name: "fast".into(),
                repo_root: root.path().join("repo"),
            },
            FederatedWorkspaceTarget {
                workspace_id: "ws_stalled".into(),
                name: "stalled".into(),
                repo_root: root.path().join("repo"),
            },
        ],
        runtime: home.clone(),
        cost_ms: AtomicU64::new(0),
        stalled: Some(StalledWorkspace {
            selector: "ws_stalled".into(),
            gate: Arc::clone(&gate),
        }),
        stalled_doctor: None,
        fail_selector: None,
        opens: AtomicU64::new(0),
    });
    let runtime = orbit_core::runtime::with_workspace_catalog(home, catalog);
    let session = ToolSessionContext {
        effective_capabilities: [McpCapability::Operator].into(),
        ..Default::default()
    };

    let started = Instant::now();
    let response = orbit_core::app::attention::query_with_workspace_timeout_for_test(
        runtime.clone(),
        json!({"workspace": ["ws_fast", "ws_stalled"], "candidate_read": true}),
        &session,
        Duration::from_millis(150),
    )
    .expect("stalled sibling must not abort completed workspace");
    let elapsed = started.elapsed();

    {
        let (lock, cvar) = &*gate;
        *lock.lock().unwrap() = true;
        cvar.notify_all();
    }

    assert!(
        elapsed < Duration::from_secs(2),
        "stalled workspace held query for {elapsed:?}"
    );
    let items = response["items"].as_array().unwrap();
    assert!(
        items
            .iter()
            .any(|item| item["kind"] == "pilot_warning" && item["workspace"]["id"] == "ws_fast"),
        "completed workspace warning must be preserved: {response}"
    );
    let degraded = response["degraded"].as_array().unwrap();
    assert!(
        degraded.iter().any(|entry| {
            entry["scope"] == "workspace:ws_stalled" && entry["code"] == "source_timeout"
        }),
        "stalled workspace must be reported as source_timeout: {response}"
    );
    let echoed = response["filters"]["workspace"].as_array().unwrap();
    assert_eq!(echoed.len(), 1, "{response}");
    assert_eq!(echoed[0]["id"], "ws_fast", "{response}");
}

#[test]
fn a_stale_selector_in_a_candidate_batch_preserves_available_workspace() {
    let (root, home) = setup_flagged_home();
    let catalog = Arc::new(HostFleet {
        targets: vec![FederatedWorkspaceTarget {
            workspace_id: "ws_fast".into(),
            name: "fast".into(),
            repo_root: root.path().join("repo"),
        }],
        runtime: home.clone(),
        cost_ms: AtomicU64::new(0),
        stalled: None,
        stalled_doctor: None,
        fail_selector: Some("ws_stale".into()),
        opens: AtomicU64::new(0),
    });
    let runtime = orbit_core::runtime::with_workspace_catalog(home, catalog);

    let candidate_session = ToolSessionContext {
        effective_capabilities: [McpCapability::Operator].into(),
        mcp_client_name: Some("orbit-federated-mux".into()),
        ..Default::default()
    };
    let candidate =
        orbit_core::adapter::command::execute_tool_command_dispatch_with_session_context(
            &runtime,
            "orbit.attention",
            json!({"workspace": ["ws_fast", "ws_stale"], "candidate_read": true}),
            None,
            None,
            orbit_core::adapter::command::ToolEntryPoint::Mcp,
            candidate_session,
        )
        .expect("candidate read must degrade stale selector instead of aborting")
        .value;
    assert!(
        candidate["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["kind"] == "pilot_warning" && item["workspace"]["id"] == "ws_fast"),
        "available workspace warning must be preserved: {candidate}"
    );
    assert!(
        candidate["degraded"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| {
                entry["scope"] == "workspace:ws_stale" && entry["code"] == "source_unavailable"
            }),
        "stale selector must be reported in degraded: {candidate}"
    );

    // Public (non-candidate) reads must continue failing closed on unknown selectors.
    let session = ToolSessionContext {
        effective_capabilities: [McpCapability::Operator].into(),
        ..Default::default()
    };
    let error = orbit_core::adapter::command::execute_tool_command_dispatch_with_session_context(
        &runtime,
        "orbit.attention",
        json!({"workspace": ["ws_fast", "ws_stale"]}),
        None,
        None,
        orbit_core::adapter::command::ToolEntryPoint::Mcp,
        session,
    )
    .expect_err("public read must still reject unknown workspace selectors");
    assert!(
        error.to_string().contains("unknown_workspace"),
        "unexpected error: {error}"
    );
}

#[test]
fn a_stalled_singleton_workspace_times_out_at_the_deadline_before_open_releases() {
    let (root, home) = setup_flagged_home();
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let done = Arc::new((Mutex::new(false), Condvar::new()));
    let released_by_watchdog = Arc::new(AtomicBool::new(false));
    let catalog = Arc::new(HostFleet {
        targets: vec![FederatedWorkspaceTarget {
            workspace_id: "ws_stalled".into(),
            name: "stalled".into(),
            repo_root: root.path().join("repo"),
        }],
        runtime: home.clone(),
        cost_ms: AtomicU64::new(0),
        stalled: Some(StalledWorkspace {
            selector: "ws_stalled".into(),
            gate: Arc::clone(&gate),
        }),
        stalled_doctor: None,
        fail_selector: None,
        opens: AtomicU64::new(0),
    });
    let runtime = orbit_core::runtime::with_workspace_catalog(home, catalog);
    let session = ToolSessionContext {
        effective_capabilities: [McpCapability::Operator].into(),
        ..Default::default()
    };

    // Release the stalled open after 1.5s only if the query fails to return at
    // its 150ms deadline, so an unfixed synchronous read fails instead of hanging.
    let watchdog = {
        let gate = Arc::clone(&gate);
        let done = Arc::clone(&done);
        let released_by_watchdog = Arc::clone(&released_by_watchdog);
        std::thread::spawn(move || {
            let (lock, cvar) = &*done;
            let (finished, _) = cvar
                .wait_timeout_while(
                    lock.lock().unwrap(),
                    Duration::from_millis(1500),
                    |finished| !*finished,
                )
                .unwrap();
            if !*finished {
                released_by_watchdog.store(true, Ordering::Release);
                let (gate_lock, gate_cvar) = &*gate;
                *gate_lock.lock().unwrap() = true;
                gate_cvar.notify_all();
            }
        })
    };

    let started = Instant::now();
    let response = orbit_core::app::attention::query_with_workspace_timeout_for_test(
        runtime.clone(),
        json!({"workspace": ["ws_stalled"], "candidate_read": true}),
        &session,
        Duration::from_millis(150),
    )
    .expect("stalled singleton workspace must degrade instead of failing");
    let elapsed = started.elapsed();

    let timed_out_before_release = !released_by_watchdog.load(Ordering::Acquire);
    {
        let (done_lock, done_cvar) = &*done;
        *done_lock.lock().unwrap() = true;
        done_cvar.notify_all();
    }
    {
        let (gate_lock, gate_cvar) = &*gate;
        *gate_lock.lock().unwrap() = true;
        gate_cvar.notify_all();
    }
    watchdog.join().unwrap();

    assert!(
        timed_out_before_release,
        "one-target attention read must return at the deadline before the stalled open is released (elapsed: {elapsed:?})"
    );
    assert!(
        elapsed < Duration::from_secs(2),
        "stalled singleton workspace held query for {elapsed:?}"
    );
    assert!(
        response["items"].as_array().unwrap().is_empty(),
        "timed out singleton workspace must not return items: {response}"
    );
    let degraded = response["degraded"].as_array().unwrap();
    assert!(
        degraded.iter().any(|entry| {
            entry["scope"] == "workspace:ws_stalled" && entry["code"] == "source_timeout"
        }),
        "stalled singleton workspace must be reported as source_timeout: {response}"
    );
    assert!(
        response["filters"]["workspace"]
            .as_array()
            .unwrap()
            .is_empty(),
        "timed out singleton workspace must not be echoed as read: {response}"
    );
}

#[test]
fn a_completed_singleton_workspace_within_deadline_returns_items_and_degradation() {
    let (root, home) = setup_flagged_home();
    let catalog = Arc::new(HostFleet {
        targets: vec![FederatedWorkspaceTarget {
            workspace_id: "ws_fast".into(),
            name: "fast".into(),
            repo_root: root.path().join("repo"),
        }],
        runtime: home.clone(),
        cost_ms: AtomicU64::new(20),
        stalled: None,
        stalled_doctor: None,
        fail_selector: None,
        opens: AtomicU64::new(0),
    });
    let runtime = orbit_core::runtime::with_workspace_catalog(home, catalog);
    let session = ToolSessionContext {
        effective_capabilities: [McpCapability::Agent].into(),
        ..Default::default()
    };

    let response = orbit_core::app::attention::query_with_workspace_timeout_for_test(
        runtime.clone(),
        json!({"workspace": ["ws_fast"], "candidate_read": true}),
        &session,
        Duration::from_secs(2),
    )
    .expect("in-deadline singleton read must succeed");

    let items = response["items"].as_array().unwrap();
    assert!(
        items
            .iter()
            .any(|item| item["kind"] == "pilot_warning" && item["workspace"]["id"] == "ws_fast"),
        "completed singleton workspace warning must be preserved: {response}"
    );
    let degraded = response["degraded"].as_array().unwrap();
    assert!(
        degraded
            .iter()
            .any(|entry| entry["scope"] == "workspace:ws_fast" && entry["code"] == "capability"),
        "completed singleton workspace degradation must be preserved: {response}"
    );
    assert!(
        !degraded
            .iter()
            .any(|entry| entry["code"] == "source_timeout"),
        "completed singleton workspace must not report source_timeout: {response}"
    );
    let echoed = response["filters"]["workspace"].as_array().unwrap();
    assert_eq!(echoed.len(), 1, "{response}");
    assert_eq!(echoed[0]["id"], "ws_fast", "{response}");
}

/// One source that stalls past the deadline costs only the answers still
/// owed: what the other sources returned is kept [ORB-41009].
#[test]
fn a_stalled_source_keeps_the_items_of_the_sources_that_finished() {
    let (root, home) = setup_flagged_home();
    let gate = Gate::default();
    let catalog = Arc::new(HostFleet {
        targets: vec![FederatedWorkspaceTarget {
            workspace_id: "ws_slow".into(),
            name: "slow".into(),
            repo_root: root.path().join("repo"),
        }],
        runtime: home.clone(),
        cost_ms: AtomicU64::new(0),
        stalled: None,
        stalled_doctor: Some(Arc::clone(&gate)),
        fail_selector: None,
        opens: AtomicU64::new(0),
    });
    let runtime = orbit_core::runtime::with_workspace_catalog(home, catalog);
    let session = ToolSessionContext {
        effective_capabilities: [McpCapability::Operator].into(),
        ..Default::default()
    };

    let response = orbit_core::app::attention::query_with_workspace_timeout_for_test(
        runtime,
        json!({"workspace": ["ws_slow"], "candidate_read": true}),
        &session,
        Duration::from_secs(2),
    )
    .expect("a stalled source must degrade instead of failing");
    *gate.0.lock().unwrap() = true;
    gate.1.notify_all();

    let kinds = response["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["kind"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        kinds,
        ["pilot_warning", "pilot_hold"],
        "a finished source's items must be returned: {response}"
    );
    // Host health stalled and `ci_red` is read after it: neither answered, so
    // neither may look empty and complete. No finished source times out.
    let timed_out = response["degraded"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|entry| entry["code"] == "source_timeout")
        .map(|entry| {
            assert_eq!(entry["scope"], "workspace:ws_slow", "{response}");
            entry["kind"].as_str().unwrap()
        })
        .collect::<BTreeSet<_>>();
    assert_eq!(
        timed_out,
        BTreeSet::from(["ci_red", "host_unhealthy"]),
        "{response}"
    );
    assert_eq!(
        response["filters"]["workspace"][0]["id"], "ws_slow",
        "a partly read workspace is echoed as read: {response}"
    );
}
