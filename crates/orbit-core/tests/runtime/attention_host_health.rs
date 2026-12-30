//! The attention read's host health runs the doctor's workspace probes
//! except the slow ones. A probe whose reads grow with the host's history,
//! such as the store-retention payload scan of every workspace partition,
//! stays in `orbit doctor`: on a long-lived host it alone outran the
//! federated fan-out budget.

use orbit_common::{Env, OrbitError};
use orbit_core::app::doctor::{
    BrowserKit, Host, OrphanTaskStoreRemoval, TaskStorePartitions, WorkspaceDoctorResult,
    WorkspaceDoctorStatus, attention_workspace_doctor, doctor_report_probes,
};
use orbit_core::app::routine::RoutineStatusReport;
use orbit_core::runtime::workspace::catalog::{
    FederatedWorkspaceTarget, WorkspaceCatalog, WorkspaceScope,
};
use orbit_core::runtime::{Run, WorkspaceRuntimeBinding};
use orbit_exec::browser_kit::KitLayout;
use orbit_types::identity::CrewEnvVar;
use orbit_types::tool::{
    ATTENTION_REASON_FULL_MAX_CHARS, ATTENTION_REASON_MAX_CHARS, AttentionHealthCheck,
    McpCapability, ToolSessionContext,
};
use orbit_types::workflow::ShipMode;
use orbit_types::workspace::WorkspaceCheckoutRole;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

const CONFIG: &str =
    "[workflow]\ndefault_crew = \"sol\"\n\n[crews.sol]\nprovider = \"codex\"\nmodel = \"test\"\n";

/// The doctor's host reads. Only the store opener answers for real: the
/// database probe opens the fixture's database through it.
pub(super) struct NoHost;

impl Host for NoHost {
    fn hosts_row(
        &self,
        _env: &orbit_common::Env,
        _global_root: &Path,
        _owner: Option<&str>,
    ) -> WorkspaceDoctorResult {
        WorkspaceDoctorResult {
            check_name: "hosts".into(),
            status: WorkspaceDoctorStatus::Skipped,
            message: "no registered hosts".into(),
            remediation: None,
            call: None,
            duration_ms: 0,
        }
    }

    fn registered_mcp_clients(
        &self,
        _repo_root: &Path,
        _workspace_id: Option<&str>,
        _home_dir: Option<&Path>,
        _env: &Env,
    ) -> Vec<String> {
        Vec::new()
    }

    fn routine_statuses(
        &self,
        _env: &orbit_common::Env,
        _global_root: &Path,
    ) -> Result<RoutineStatusReport, OrbitError> {
        Err(OrbitError::Execution("no routines in this fixture".into()))
    }

    fn store_opener(&self) -> orbit_core::app::routine::StoreOpener {
        orbit_core::app::workspace::store_opener()
    }

    fn crew_source_environment_warnings(
        &self,
        _global_root: &Path,
        _crews: &[(String, Vec<CrewEnvVar>)],
        _env: &Env,
    ) -> orbit_core::app::doctor::CrewSourceWarnings {
        Default::default()
    }

    fn browser_kit(&self, _layout: &KitLayout, _env: &Env) -> BrowserKit {
        unreachable!("no workspace probe reads the browser kit")
    }

    fn find_in_path(&self, _program: &str, _path: &str) -> Option<PathBuf> {
        None
    }

    fn task_store_partitions(
        &self,
        _global_root: &Path,
    ) -> Result<Option<TaskStorePartitions>, OrbitError> {
        Ok(None)
    }

    fn remove_unclaimed_task_stores(
        &self,
        _global_root: &Path,
    ) -> Result<OrphanTaskStoreRemoval, OrbitError> {
        unreachable!("a read removes nothing")
    }
}

/// One registered workspace whose host health is the attention doctor read,
/// as the registry catalog serves it.
pub(super) struct DoctoredWorkspace {
    pub(super) target: FederatedWorkspaceTarget,
    pub(super) runtime: Run,
    pub(super) doctor_reads: AtomicUsize,
    pub(super) host: Box<dyn Host>,
}

impl WorkspaceCatalog for DoctoredWorkspace {
    fn attention_doctor_checks(
        &self,
        runtime: &orbit_runtime::Stored,
    ) -> Result<Option<Vec<AttentionHealthCheck>>, OrbitError> {
        self.doctor_reads.fetch_add(1, Ordering::Relaxed);
        let rows = attention_workspace_doctor(
            &orbit_runtime::Run::open(runtime.clone())?,
            &Env::from_vars(Vec::<(String, String)>::new()),
            self.host.as_ref(),
        )?;
        Ok(Some(
            rows.into_iter()
                .filter_map(|row| {
                    let status = match row.status {
                        WorkspaceDoctorStatus::Error => "error",
                        WorkspaceDoctorStatus::Warning => "warning",
                        _ => return None,
                    };
                    Some(AttentionHealthCheck {
                        check: row.check_name,
                        status: status.into(),
                        message: row.message,
                        remediation: row.remediation,
                    })
                })
                .collect(),
        ))
    }

    fn resolve_scope(
        &self,
        _scope: &WorkspaceScope,
    ) -> Result<Vec<FederatedWorkspaceTarget>, OrbitError> {
        Ok(vec![self.target.clone()])
    }

    fn open(
        &self,
        _target: &FederatedWorkspaceTarget,
    ) -> Result<orbit_runtime::Stored, OrbitError> {
        Ok(self.runtime.stored().clone())
    }
}

struct StubDoctorCatalog {
    target: FederatedWorkspaceTarget,
    runtime: Run,
    checks: Vec<AttentionHealthCheck>,
}

impl WorkspaceCatalog for StubDoctorCatalog {
    fn attention_doctor_checks(
        &self,
        _runtime: &orbit_runtime::Stored,
    ) -> Result<Option<Vec<AttentionHealthCheck>>, OrbitError> {
        Ok(Some(self.checks.clone()))
    }

    fn resolve_scope(
        &self,
        _scope: &WorkspaceScope,
    ) -> Result<Vec<FederatedWorkspaceTarget>, OrbitError> {
        Ok(vec![self.target.clone()])
    }

    fn open(
        &self,
        _target: &FederatedWorkspaceTarget,
    ) -> Result<orbit_runtime::Stored, OrbitError> {
        Ok(self.runtime.stored().clone())
    }
}

/// Job runs filed under `count` other workspace partitions of the host
/// store, as a long-lived host accumulates them.
fn seed_partitions(runtime: &Run, from: usize, count: usize) {
    let db = rusqlite::Connection::open(runtime.base().global_root().join("orbit.db")).unwrap();
    let at = "2026-01-01T00:00:00+00:00";
    for index in from..from + count {
        db.execute(
            "INSERT INTO job_runs(run_id, workspace_id, job_id, attempt, state, scheduled_at,
                 started_at, finished_at, created_at)
             VALUES (?1, ?2, 'task_pr_pipeline', 1, 'success', ?3, ?3, ?3, ?3)",
            rusqlite::params![format!("jrun-old-{index}"), format!("ws_old_{index}"), at],
        )
        .unwrap();
    }
}

/// Payload scans one store-retention probe makes, the probe `orbit doctor`
/// runs and the attention read leaves out.
fn store_retention_scans(runtime: &Run) -> u64 {
    let probe = doctor_report_probes()
        .find(|probe| probe.name == "store-retention")
        .expect("the doctor reports store retention");
    let before = orbit_core::test_support::retention_payload_scans();
    let env = Env::from_vars(Vec::<(String, String)>::new());
    let rows = probe.run(runtime, &env, false, &NoHost);
    assert_eq!(rows.len(), 1, "{}", rows[0].message);
    orbit_core::test_support::retention_payload_scans() - before
}

pub(super) fn attention_host_health(runtime: &Run) -> (Value, u64) {
    let session = ToolSessionContext {
        effective_capabilities: [McpCapability::Operator].into(),
        ..Default::default()
    };
    let before = orbit_core::test_support::retention_payload_scans();
    let response =
        orbit_core::adapter::command::execute_tool_command_dispatch_with_session_context(
            runtime,
            "orbit.attention",
            json!({"kind": "host_unhealthy", "all": true}),
            None,
            None,
            orbit_core::adapter::command::ToolEntryPoint::Mcp,
            session,
        )
        .map(|outcome| outcome.value)
        .unwrap_or_else(|error| panic!("attention call failed: {error}"));
    (
        response,
        orbit_core::test_support::retention_payload_scans() - before,
    )
}

#[test]
fn attention_host_health_scans_no_store_history_however_many_partitions() {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("home/.orbit");
    let orbit = root.path().join("repo/.orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&orbit).unwrap();
    std::fs::write(orbit.join("config.toml"), CONFIG).unwrap();
    let home = orbit_core::composition::from_roots(&global, &orbit).unwrap();
    let catalog = Arc::new(DoctoredWorkspace {
        target: FederatedWorkspaceTarget {
            workspace_id: home.base().workspace_id().unwrap(),
            name: home.base().workspace_label(),
            repo_root: root.path().join("repo"),
        },
        runtime: home.clone(),
        doctor_reads: AtomicUsize::new(0),
        host: Box::new(NoHost),
    });
    let runtime = orbit_core::runtime::with_workspace_catalog(home, catalog.clone());

    seed_partitions(&runtime, 0, 2);
    let doctor_few = store_retention_scans(&runtime);
    let (few, attention_few) = attention_host_health(&runtime);
    seed_partitions(&runtime, 2, 6);
    let doctor_many = store_retention_scans(&runtime);
    let (many, attention_many) = attention_host_health(&runtime);

    assert!(
        doctor_many >= doctor_few + 6,
        "the doctor's store-retention scan grows with the partitions: {doctor_few} then \
         {doctor_many}"
    );
    assert_eq!(
        catalog.doctor_reads.load(Ordering::Relaxed),
        2,
        "each attention read ran the doctor's workspace checks once"
    );
    for response in [&few, &many] {
        assert!(
            response["degraded"].as_array().unwrap().is_empty(),
            "host health was read: {response}"
        );
    }
    assert_eq!(
        (attention_few, attention_many),
        (0, 0),
        "the attention read's host health makes no store-history scan"
    );
}

#[test]
fn doctor_and_attention_treat_owner_run_review_as_expected_on_replicas() {
    if !super::dispatch_admission::isolated(
        "attention_host_health::doctor_and_attention_treat_owner_run_review_as_expected_on_replicas",
    ) {
        return;
    }
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let repo = root.path().join("repo");
    let global = root.path().join("home/.orbit");
    let orbit = repo.join(".orbit");
    let definitions = orbit.join("auto_tasks");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&definitions).unwrap();
    std::fs::write(orbit.join("config.toml"), CONFIG).unwrap();
    for args in [
        &["init", "--initial-branch=main"][..],
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "--allow-empty",
            "-m",
            "Baseline",
        ],
    ] {
        let git = crate::git_test_support::run(&repo, args).unwrap();
        assert!(git.success, "{}", git.stderr);
    }
    let write_definition = |name: &str, branch: &str, owner: Option<&str>| {
        let owner = owner
            .map(|machine| format!("    owner_machine: {machine}\n"))
            .unwrap_or_default();
        std::fs::write(
            definitions.join(format!("{name}.yaml")),
            format!(
                "schemaVersion: 1
name: {name}
enabled: true
schedule:
  deliveries_landed:
    branch: {branch}
    threshold: 1
    max_wait_minutes: 60
    coverage: landed_code_review_v1
{owner}template:
  title: Review delivered code
"
            ),
        )
        .unwrap();
    };
    write_definition("delivery-code-review", "main", None);

    let open = |role, local_machine: &str| {
        let workspace_id = "ws_review_replica".to_string();
        let runtime = orbit_core::composition::from_roots_with_binding(
            &global,
            &orbit,
            WorkspaceRuntimeBinding {
                logical_workspace_id: workspace_id.clone(),
                task_partition_id: workspace_id,
                owner_machine_id: Some("hm_owner".into()),
                checkout_role: Some(role),
                repo_root: repo.clone(),
                ship_mode: ShipMode::Local,
                base_branch: Some("main".into()),
            },
        )
        .unwrap();
        orbit_core::runtime::with_automation_machine_identity(runtime, Some(local_machine.into()))
    };
    let inspect = |runtime: &Run, check| {
        doctor_report_probes()
            .find(|probe| probe.name == check)
            .unwrap()
            .run(runtime, runtime.base().env(), false, &NoHost)
            .remove(0)
    };
    let attention = |runtime: Run| {
        let catalog = Arc::new(DoctoredWorkspace {
            target: FederatedWorkspaceTarget {
                workspace_id: runtime.base().workspace_id().unwrap(),
                name: runtime.base().workspace_label(),
                repo_root: repo.clone(),
            },
            runtime: runtime.clone(),
            doctor_reads: AtomicUsize::new(0),
            host: Box::new(NoHost),
        });
        let (response, _) = attention_host_health(&orbit_core::runtime::with_workspace_catalog(
            runtime, catalog,
        ));
        assert_eq!(response["degraded"], json!([]), "{response}");
        response
    };

    let replica = open(WorkspaceCheckoutRole::Replica, "hm_replica");
    let review = inspect(&replica, "review");
    assert_eq!(review.status, WorkspaceDoctorStatus::Ok, "{review:?}");
    assert!(review.message.contains("hm_owner"), "{review:?}");
    assert!(review.remediation.is_none(), "{review:?}");
    let consumers = inspect(&replica, "automation-consumers");
    assert_eq!(consumers.status, WorkspaceDoctorStatus::Ok, "{consumers:?}");

    // A different definition can still generate an ownership warning on the replica.
    write_definition("other-consumer", "main", Some("hm_elsewhere"));
    let consumers = inspect(&replica, "automation-consumers");
    assert_eq!(
        consumers.status,
        WorkspaceDoctorStatus::Warning,
        "{consumers:?}"
    );
    assert!(
        consumers.message.contains("other-consumer"),
        "{consumers:?}"
    );
    assert!(
        !consumers.message.contains("delivery-code-review"),
        "{consumers:?}"
    );
    let response = attention(replica.clone());
    let details = &response["items"][0]["detail"];
    let checks = details["checks"].as_array().unwrap();
    assert!(
        checks
            .iter()
            .any(|check| check["check"] == "automation-consumers"),
        "{response}"
    );
    assert!(
        checks.iter().all(|check| check["check"] != "review"),
        "{response}"
    );
    assert_eq!(details["work_stopped"], false, "{response}");

    let conflicting = orbit_core::runtime::with_coordination_write_owner(
        replica.clone(),
        Some("hm_conflicting".into()),
    );
    let review = inspect(&conflicting, "review");
    assert_eq!(review.status, WorkspaceDoctorStatus::Error, "{review:?}");
    assert!(
        review.message.contains("ownership_unresolved"),
        "{review:?}"
    );
    let consumers = inspect(&conflicting, "automation-consumers");
    assert!(
        consumers.message.contains("delivery-code-review"),
        "{consumers:?}"
    );

    write_definition("delivery-code-review", "main", Some("hm_elsewhere"));
    let review = inspect(&replica, "review");
    assert_eq!(review.status, WorkspaceDoctorStatus::Error, "{review:?}");
    assert!(review.message.contains("owned_elsewhere"), "{review:?}");
    let consumers = inspect(&replica, "automation-consumers");
    assert!(
        consumers.message.contains("delivery-code-review"),
        "{consumers:?}"
    );

    write_definition("delivery-code-review", "missing", None);
    let owner = open(WorkspaceCheckoutRole::Owner, "hm_owner");
    let review = inspect(&owner, "review");
    assert_eq!(review.status, WorkspaceDoctorStatus::Error, "{review:?}");
    let consumers = inspect(&owner, "automation-consumers");
    assert!(
        consumers.message.contains("delivery-code-review"),
        "{consumers:?}"
    );
    let response = attention(owner);
    assert_eq!(
        response["items"][0]["detail"]["work_stopped"], true,
        "{response}"
    );
}

#[test]
fn doctor_host_unhealthy_next_summary_keeps_whole_hint_up_to_full_bound() {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("home/.orbit");
    let orbit = root.path().join("repo/.orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&orbit).unwrap();
    std::fs::write(orbit.join("config.toml"), CONFIG).unwrap();
    let home = orbit_core::composition::from_roots(&global, &orbit).unwrap();
    let target = FederatedWorkspaceTarget {
        workspace_id: home.base().workspace_id().unwrap(),
        name: home.base().workspace_label(),
        repo_root: root.path().join("repo"),
    };

    let trailing_cmd = "orbit auto-task disable delivery-review";
    let medium_hint = format!(
        "`delivery-review` is refused because its resolved owner is another host; \
         `orbit auto-task show delivery-review --preview` reports the coverage debt it is \
         holding. For each named definition either make this host the resolved owner \
         (set `schedule.deliveries_landed.owner_machine`, or register this workspace's \
         owner machine when none resolves) or disable it here with `{trailing_cmd}`."
    );
    let medium_len = medium_hint.chars().count();
    assert!(
        medium_len > ATTENTION_REASON_MAX_CHARS && medium_len <= ATTENTION_REASON_FULL_MAX_CHARS,
        "expected hint length in (240, 2000], got {medium_len}"
    );

    let read_next_summary = |remediation: String| -> String {
        let catalog = Arc::new(StubDoctorCatalog {
            target: target.clone(),
            runtime: home.clone(),
            checks: vec![AttentionHealthCheck {
                check: "automation-consumers".into(),
                status: "warning".into(),
                message: "1 enabled delivery definition this host can never admit work for".into(),
                remediation: Some(remediation),
            }],
        });
        let runtime = orbit_core::runtime::with_workspace_catalog(home.clone(), catalog);
        let (response, _) = attention_host_health(&runtime);
        let items = response["items"].as_array().unwrap();
        assert_eq!(
            items.len(),
            1,
            "expected one host_unhealthy item: {response}"
        );
        assert_eq!(items[0]["detail"]["cause"], "doctor");
        items[0]["next"]["summary"]
            .as_str()
            .expect("next.summary must be a string")
            .to_string()
    };

    let medium_summary = read_next_summary(medium_hint.clone());
    assert_eq!(medium_summary, medium_hint);
    assert!(
        medium_summary.contains(trailing_cmd),
        "next.summary must preserve the trailing command: {medium_summary}"
    );
    assert!(
        !medium_summary.ends_with('…'),
        "next.summary must not truncate a hint within the full bound: {medium_summary}"
    );

    let over_limit_hint = format!(
        "{} `{trailing_cmd}`.",
        "word ".repeat(ATTENTION_REASON_FULL_MAX_CHARS / 4)
    );
    assert!(over_limit_hint.chars().count() > ATTENTION_REASON_FULL_MAX_CHARS);
    let over_limit_summary = read_next_summary(over_limit_hint.clone());
    assert_eq!(
        over_limit_summary.chars().count(),
        ATTENTION_REASON_FULL_MAX_CHARS
    );
    assert!(
        over_limit_summary.ends_with('…'),
        "over-limit next.summary must end with ellipsis: {over_limit_summary}"
    );
    assert!(
        over_limit_hint.starts_with(over_limit_summary.trim_end_matches('…')),
        "over-limit next.summary must be a prefix of the hint"
    );
}
