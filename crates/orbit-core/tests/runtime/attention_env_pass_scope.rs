//! A resident cycle's sandbox cannot read the service environment or
//! `~/.orbit/clock.env`, so a pass-listed name its own process lacks is not
//! evidence about a drain's launch environment. The doctor row reports that as
//! unverified and keeps a source verified absent for its launch environment as
//! the setup warning; `orbit.attention` carries both rows by check name.
//! Fixtures name variables and statuses only, never a credential value.

use orbit_common::{EnvSnapshot, OrbitError};
use orbit_core::app::doctor::{
    BrowserKit, CrewSourceWarnings, Host, OrphanTaskStoreRemoval, TaskStorePartitions,
    WorkspaceDoctorResult, WorkspaceDoctorStatus, doctor_report_probes,
};
use orbit_core::app::routine::RoutineStatusReport;
use orbit_core::runtime::Run;
use orbit_core::runtime::workspace::catalog::FederatedWorkspaceTarget;
use orbit_exec::browser_kit::KitLayout;
use orbit_types::identity::CrewEnvVar;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicUsize;

use super::attention_host_health::{DoctoredWorkspace, NoHost, attention_host_health};

const PASSED: &str = "FIXTURE_PASSED_SOURCE_ABSENT";

const VERIFIED_ABSENT: &str = "crew `fixture` env source ORBIT_FIXTURE_CREW_SOURCE is unset or \
                               empty in the managed service environment: orbit-sweep.service";

/// A host whose managed-service check already read the launch environment.
struct ServiceHost(NoHost);

impl Host for ServiceHost {
    fn hosts_row(
        &self,
        env: &orbit_common::EnvSnapshot,
        global_root: &Path,
        owner: Option<&str>,
    ) -> WorkspaceDoctorResult {
        self.0.hosts_row(env, global_root, owner)
    }

    fn registered_mcp_clients(
        &self,
        repo_root: &Path,
        workspace_id: Option<&str>,
        home_dir: Option<&Path>,
        env: &EnvSnapshot,
    ) -> Vec<String> {
        self.0
            .registered_mcp_clients(repo_root, workspace_id, home_dir, env)
    }

    fn routine_statuses(
        &self,
        env: &orbit_common::EnvSnapshot,
        global_root: &Path,
    ) -> Result<RoutineStatusReport, OrbitError> {
        self.0.routine_statuses(env, global_root)
    }

    fn store_opener(&self) -> orbit_core::app::routine::StoreOpener {
        self.0.store_opener()
    }

    fn crew_source_environment_warnings(
        &self,
        _global_root: &Path,
        _crews: &[(String, Vec<CrewEnvVar>)],
        _env: &EnvSnapshot,
    ) -> CrewSourceWarnings {
        CrewSourceWarnings {
            verified: vec![VERIFIED_ABSENT.to_string()],
            unverified: Vec::new(),
        }
    }

    fn browser_kit(&self, layout: &KitLayout, env: &EnvSnapshot) -> BrowserKit {
        self.0.browser_kit(layout, env)
    }

    fn find_in_path(&self, program: &str, path: &str) -> Option<PathBuf> {
        self.0.find_in_path(program, path)
    }

    fn task_store_partitions(
        &self,
        global_root: &Path,
    ) -> Result<Option<TaskStorePartitions>, OrbitError> {
        self.0.task_store_partitions(global_root)
    }

    fn remove_unclaimed_task_stores(
        &self,
        global_root: &Path,
    ) -> Result<OrphanTaskStoreRemoval, OrbitError> {
        self.0.remove_unclaimed_task_stores(global_root)
    }
}

/// A workspace whose `execution.env.pass` names a variable this process lacks.
/// `sandboxed` lays the sentinel an agent sandbox binds over the plugin state.
fn runtime(root: &Path, sandboxed: bool) -> Run {
    let global = root.join("home/.orbit");
    let orbit = root.join("repo/.orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&orbit).unwrap();
    let pass = format!("[execution.env]\npass = [\"HOME\", \"PATH\", \"{PASSED}\"]\n");
    std::fs::write(
        orbit.join("config.toml"),
        format!(
            "[workflow]\ndefault_crew = \"sol\"\n\n[crews.sol]\nprovider = \"codex\"\nmodel = \
             \"test\"\n\n{pass}"
        ),
    )
    .unwrap();
    // The pass list is an operator-scope key: the global config holds it too.
    std::fs::write(global.join("config.toml"), pass).unwrap();
    if sandboxed {
        let plugins = global.join("state/plugins");
        std::fs::create_dir_all(&plugins).unwrap();
        std::fs::write(plugins.join(".orbit-brokered"), "").unwrap();
    }
    orbit_core::composition::from_roots(&global, &orbit).unwrap()
}

fn env_pass_rows(runtime: &Run, host: &dyn Host) -> Vec<WorkspaceDoctorResult> {
    let probe = doctor_report_probes()
        .find(|probe| probe.name == "env-pass")
        .expect("the doctor reports env-pass");
    probe.run(runtime, &EnvSnapshot::capture(), false, host)
}

#[test]
fn unreadable_scope_is_unverified_and_verified_absence_still_warns() {
    let root = tempfile::tempdir().unwrap();
    let runtime = runtime(root.path(), true);
    let rows = env_pass_rows(&runtime, &ServiceHost(NoHost));
    let by_name = |name: &str| rows.iter().find(|row| row.check_name == name);

    let verified = by_name("env-pass").expect("the verified absence keeps its row");
    assert_eq!(verified.status, WorkspaceDoctorStatus::Warning);
    assert!(verified.message.contains(VERIFIED_ABSENT), "{verified:?}");
    assert!(!verified.message.contains(PASSED), "{verified:?}");

    let unverified = by_name("env-pass-unverified").expect("the hidden scope has its own row");
    assert_eq!(unverified.status, WorkspaceDoctorStatus::Warning);
    assert!(unverified.message.contains(PASSED), "{unverified:?}");
    assert!(
        unverified
            .message
            .starts_with("unverified, not known absent"),
        "{unverified:?}"
    );
    assert!(
        !unverified
            .message
            .contains("unset or empty in this process"),
        "a sandbox miss is not reported as absence: {unverified:?}"
    );
}

#[test]
fn visible_scope_still_warns_that_the_passed_source_is_unset() {
    let root = tempfile::tempdir().unwrap();
    let runtime = runtime(root.path(), false);
    let rows = env_pass_rows(&runtime, &NoHost);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].check_name, "env-pass");
    assert_eq!(rows[0].status, WorkspaceDoctorStatus::Warning);
    assert!(rows[0].message.contains(PASSED), "{:?}", rows[0]);
}

#[test]
fn attention_keeps_verified_and_unverified_rows_apart() {
    let root = tempfile::tempdir().unwrap();
    let home = runtime(root.path(), true);
    let catalog = Arc::new(DoctoredWorkspace {
        target: FederatedWorkspaceTarget {
            workspace_id: home.base().workspace_id().unwrap(),
            name: home.base().workspace_label(),
            repo_root: root.path().join("repo"),
        },
        runtime: home.clone(),
        doctor_reads: AtomicUsize::new(0),
        host: Box::new(ServiceHost(NoHost)),
    });
    let runtime = orbit_core::runtime::with_workspace_catalog(home, catalog);
    let (response, _) = attention_host_health(&runtime);
    let checks = response["items"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|item| {
            item["detail"]["checks"]
                .as_array()
                .cloned()
                .unwrap_or_default()
        })
        .collect::<Vec<_>>();
    let message = |name: &str| {
        checks
            .iter()
            .find(|check| check["check"] == name)
            .map(|check| check["message"].as_str().unwrap().to_string())
            .unwrap_or_else(|| panic!("no {name} check in {response}"))
    };
    assert!(message("env-pass").contains(VERIFIED_ABSENT));
    assert!(message("env-pass-unverified").contains(PASSED));
    assert!(!message("env-pass").contains(PASSED), "{response}");
}
