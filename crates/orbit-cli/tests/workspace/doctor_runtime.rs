//! Workspace doctor checks and repairs through the doctor app's exported
//! repair functions and [`doctor_report_probes`], against a runtime opened
//! on temporary roots.

#[cfg(unix)]
mod github_app_doctor {
    use orbit_core::app::doctor::{
        DoctorWorkerSpawnRefusal, WorkspaceDoctorResult, WorkspaceDoctorStatus,
        doctor_report_probes, run_doctor_report,
    };
    use serde_json::json;
    use std::collections::{BTreeMap, HashMap};
    use std::fs;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
    use std::sync::{Arc, Mutex, mpsc};
    use std::time::Duration;

    const TEST_RSA_PRIVATE_KEY_PEM: &str = "-----BEGIN PRIVATE KEY-----\n\
MIIEugIBADANBgkqhkiG9w0BAQEFAASCBKQwggSgAgEAAoIBAQCm2u0dz1peTq24\n\
hrMtjjX3pNRgq6HkFYgmXQeCM6v4I0saUprgYl+/nCzhjMYmDCmAMsSd05H/WQF3\n\
7S1s/zxip4T8n/ZK2F4d/eDbWww5zWbYNJctLvjJqbJtv5WuOzhbvoQ2Y/kVxZQn\n\
IOMKyjXD9hVj/1JMoPhDYMj0WDe3eBo6A7A2zGmAbDgZ1//AVNQlo42YBvMdlkoJ\n\
wD6y1d0cQb7gLoVNF8DHpGr39gpRqWEreO80+onas4cPFLy1a8LCq68GXNJWP4kM\n\
CEnLp69wOjafsToTEVw9CtYVHpLZq0fvG52nwQrlAxtisnMz4mVXuwlELiHBsNUf\n\
2i1EYab5AgMBAAECggEACpAvlMSMzw2iF92HOGoZZo0r2Nbkz+DBFtSq5gZJa9Mo\n\
LQlvvqbbsvC7MqhL3xrEAda09dzwED9dRW9hgdYCx6gdVjT2TbS2+KUa+CgidQJY\n\
8XUa4QRpQbMZlbMcUcR0A/LiweLAYS15/KQrW4KDtt08a3E9j5ZdQT6+WiG/nUDG\n\
AnMLUHwZcuXD1CV8c7xnp/r1BI1NGDZHkkzhaiKD7O8YF9Dm2aER6/RVjV1FBWbg\n\
jSB0tFYnjWEF6MtlaoJKqeGJuJc8mOXdcjw4IjrJw2dXfY9JFJ5b5jFMNsyJ8Uoi\n\
Vz1nYb2l7xOgxktLTnYmV5Z7N/6Xg9AXd5ESh2mHhQKBgQDerHHohl+BMs7AjQeG\n\
JZVcu5/7NYghWyfBqqGvdjaeai8m779g3ZASTfIimCERCLMRG984pqcrXYB3aem4\n\
Y5+t/JYLqp643QIoH/LvBOPkfo+eJTJSQA5Oa8Ov2V+vO21ITOXulaoI3DqR2+Pm\n\
L5sRdUPY1ho8zPb91OMUZOLVfwKBgQC/09gia2rgGNjXQTXgI4yZon6qqe0aGpSN\n\
45CaCJymU5szADrm0x8QNY/iNw7jRx4NLRfnQFfxHvIST0KyglAM3YTJizGX5FNC\n\
7dTqVBD7XjFrkNh08Rhe68wnJycOskpcmEqfwn4xcCkcAtKl1flpIE0urEjdV3kJ\n\
ejIELE9vhwKBgBNPGtWSCWgXsswJrrRYP/p5nqbW/oX99JWbqUeg1Z2pEYur0Imi\n\
zOJ5ddzAGmXyvixmoVW1RdvB0OkJ+yVtJiSdOZmrYvYe3BgEpTlK0EQ5IVUSXqm5\n\
OkRcnex6ygxU9+YEHRAyVDtOdZm+WqXUTPsXkxmTf1T0ZRqfwk07blwbAoGAN2xG\n\
mxM8CslDBVZC8aJzwgPP4xE7fvpFB4XDRq3MTMYFJkQfwIcpB27iRnKv63ylsxrf\n\
OCJABltxh1a9J4Q9CqqJ7g04Y/FFGSZMCPQHAAlj7/cmgwsRhoNMNde7EiTzFTOv\n\
A9+WxEPqrLwoDl/3MqdxhVWjq8fVIabbgpcm0EsCfwR4UYOfsGFcIJl9CAIiVRka\n\
u44WfM0XDgDiTU0/jwShujodtpLxSItBlePia5LVhCnUzAOwWNyqQ8N18Q0FP0ZQ\n\
FjOSep46iySeOWMhVNShL0N8ASafJp8HiCZe+o4C6b4dRRVHTqWC4smRLAfFfMEa\n\
BCHfmiJz+zMwgBzvMH4=\n\
-----END PRIVATE KEY-----\n";

    struct FakeDoctorAppApi {
        base_url: String,
        requests: Arc<Mutex<Vec<String>>>,
        permissions: Arc<Mutex<BTreeMap<String, String>>>,
        stop: Option<mpsc::Sender<()>>,
        worker: Option<std::thread::JoinHandle<()>>,
    }

    impl FakeDoctorAppApi {
        fn start(permissions: BTreeMap<String, String>) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback API");
            listener
                .set_nonblocking(true)
                .expect("nonblocking loopback listener");
            let addr = listener.local_addr().expect("local addr");
            let requests = Arc::new(Mutex::new(Vec::new()));
            let recorded = Arc::clone(&requests);
            let permissions = Arc::new(Mutex::new(permissions));
            let perms_ref = Arc::clone(&permissions);
            let (stop_tx, stop_rx) = mpsc::channel::<()>();
            let worker = std::thread::spawn(move || {
                loop {
                    if !matches!(stop_rx.try_recv(), Err(mpsc::TryRecvError::Empty)) {
                        break;
                    }
                    let mut stream = match listener.accept() {
                        Ok((stream, _)) => stream,
                        Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(2));
                            continue;
                        }
                        Err(_) => break,
                    };
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                    let mut buf = [0_u8; 4096];
                    let n = stream.read(&mut buf).unwrap_or(0);
                    let head = String::from_utf8_lossy(&buf[..n]);
                    let route = head
                        .lines()
                        .next()
                        .unwrap_or_default()
                        .split_whitespace()
                        .take(2)
                        .collect::<Vec<_>>()
                        .join(" ");
                    recorded.lock().unwrap().push(route.clone());

                    let (status, body) = if route == "GET /app" {
                        ("200 OK", r#"{"slug":"orbit-fixture"}"#.to_string())
                    } else if route == "POST /app/installations/99/access_tokens" {
                        let grants = perms_ref.lock().unwrap().clone();
                        (
                            "201 Created",
                            json!({
                                "token": "ghs_fixture_doctor_token",
                                "expires_at": "2099-01-01T00:00:00Z",
                                "permissions": grants,
                                "repository_selection": "selected",
                            })
                            .to_string(),
                        )
                    } else {
                        ("404 Not Found", r#"{"message":"unexpected"}"#.to_string())
                    };
                    let date = chrono::Utc::now().to_rfc2822();
                    let response = format!(
                        "HTTP/1.1 {status}\r\nDate: {date}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(response.as_bytes());
                    let _ = stream.flush();
                }
            });
            Self {
                base_url: format!("http://{addr}"),
                requests,
                permissions,
                stop: Some(stop_tx),
                worker: Some(worker),
            }
        }

        fn url(&self) -> &str {
            &self.base_url
        }

        fn requests(&self) -> Vec<String> {
            self.requests.lock().unwrap().clone()
        }

        fn set_permissions(&self, permissions: BTreeMap<String, String>) {
            *self.permissions.lock().unwrap() = permissions;
        }
    }

    impl Drop for FakeDoctorAppApi {
        fn drop(&mut self) {
            drop(self.stop.take());
            if let Some(worker) = self.worker.take() {
                let _ = worker.join();
            }
        }
    }

    fn required_grants() -> BTreeMap<String, String> {
        BTreeMap::from([
            ("metadata".to_string(), "read".to_string()),
            ("contents".to_string(), "write".to_string()),
            ("pull_requests".to_string(), "write".to_string()),
            ("checks".to_string(), "read".to_string()),
            ("statuses".to_string(), "read".to_string()),
            ("actions".to_string(), "write".to_string()),
            ("issues".to_string(), "write".to_string()),
        ])
    }

    fn init_github_repo(repo: &Path) {
        fs::create_dir_all(repo).expect("create repo dir");
        for args in [
            &["init", "-q"][..],
            &["remote", "add", "origin", "git@github.com:acme/orbit.git"][..],
        ] {
            let status = std::process::Command::new("git")
                .args(args)
                .current_dir(repo)
                .status()
                .expect("run git");
            assert!(status.success(), "git {args:?}");
        }
    }

    fn find_github_auth(rows: Vec<WorkspaceDoctorResult>) -> WorkspaceDoctorResult {
        rows.into_iter()
            .find(|row| row.check_name == "github-auth")
            .expect("github-auth row in doctor report")
    }

    pub(super) fn github_app_doctor_reports_installation_grants_and_repo_reachability() {
        let temp = tempfile::tempdir().expect("tempdir");
        let global_root = temp.path().join("global");
        let secrets_dir = global_root.join("secrets");
        let repo_root = temp.path().join("repo");
        let workspace_root = repo_root.join(".orbit");
        let bin_dir = temp.path().join("bin");
        for dir in [&global_root, &secrets_dir, &workspace_root, &bin_dir] {
            fs::create_dir_all(dir).expect("create fixture dir");
        }
        fs::set_permissions(&secrets_dir, fs::Permissions::from_mode(0o700))
            .expect("chmod secrets dir");
        let key_path = secrets_dir.join("github-app.pem");
        fs::write(&key_path, TEST_RSA_PRIVATE_KEY_PEM).expect("write test key");
        fs::set_permissions(&key_path, fs::Permissions::from_mode(0o600)).expect("chmod test key");
        fs::write(
            global_root.join("config.toml"),
            format!(
                "[github]\nauth = \"app\"\n\n[machine.github.app]\nclient_id = \"Iv1.fixture\"\ninstallation_id = 99\nprivate_key = \"{}\"\n",
                key_path.display()
            ),
        )
        .expect("write global App config");
        init_github_repo(&repo_root);

        let calls_path = bin_dir.join("calls");
        let env_path = bin_dir.join("environment");
        let unreachable_flag = bin_dir.join("unreachable");
        let gh_path = bin_dir.join("gh");
        fs::write(
            &gh_path,
            format!(
                "#!/bin/sh\n[ \"$1\" = --warm-up ] && exit 0\nprintf '%s\\n' \"$*\" >> '{}'\n/usr/bin/env > '{}'\nif [ -e '{}' ]; then\n  echo 'gh: Not Found (HTTP 404)' >&2\n  exit 1\nfi\necho '{{}}'\n",
                calls_path.display(),
                env_path.display(),
                unreachable_flag.display(),
            ),
        )
        .expect("write gh stub");
        fs::set_permissions(&gh_path, fs::Permissions::from_mode(0o700)).expect("chmod gh stub");
        let mut warm_up = std::process::Command::new(&gh_path);
        warm_up.arg("--warm-up");
        orbit_common::test_env::prime_executable(&mut warm_up);

        let system_path = std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".to_string());
        let env = orbit_common::Env::from_vars([
            (
                "PATH".to_string(),
                format!("{}:{system_path}", bin_dir.display()),
            ),
            ("HOME".to_string(), temp.path().display().to_string()),
            ("GH_TOKEN".to_string(), "personal-token".to_string()),
            (
                "GITHUB_TOKEN".to_string(),
                "personal-github-token".to_string(),
            ),
            ("GH_HOST".to_string(), "ghe.example.invalid".to_string()),
            (
                "GH_CONFIG_DIR".to_string(),
                temp.path().join("personal-gh").display().to_string(),
            ),
        ]);
        let runtime = orbit_core::composition::from_resolved_roots(
            &env,
            &global_root,
            &workspace_root,
            &workspace_root,
        )
        .expect("open App-configured runtime");

        let api = FakeDoctorAppApi::start(required_grants());

        // Non-operator probe must not contact GitHub or spawn gh.
        let non_operator = doctor_report_probes()
            .find(|probe| probe.name == "github-auth")
            .expect("github-auth probe")
            .run(
                &runtime,
                runtime.base().env(),
                false,
                orbit_cmd::doctor_host().as_ref(),
            );
        assert_eq!(non_operator.len(), 1, "{non_operator:?}");
        assert_eq!(non_operator[0].status, WorkspaceDoctorStatus::Skipped);
        assert!(
            non_operator[0].message.contains("mode app (global)")
                && non_operator[0].message.contains("github.com/acme/orbit"),
            "{}",
            non_operator[0].message
        );
        assert!(api.requests().is_empty(), "{:?}", api.requests());
        assert!(!calls_path.exists(), "non-operator probe must not run gh");

        let run_app_doctor = || {
            let _refusal = DoctorWorkerSpawnRefusal::install();
            let rows = orbit_tools::github_auth::app::with_api_base(api.url(), || {
                run_doctor_report(
                    &runtime,
                    runtime.base().env(),
                    false,
                    orbit_cmd::doctor_host().as_ref(),
                )
            });
            find_github_auth(rows)
        };

        // 1. All required grants present and repository reachable -> Ok.
        let healthy = run_app_doctor();
        assert_eq!(
            healthy.status,
            WorkspaceDoctorStatus::Ok,
            "{}",
            healthy.message
        );
        assert!(healthy.remediation.is_none(), "{healthy:?}");
        for expected in [
            "mode app (global)",
            "identity orbit-fixture[bot]",
            "repository selection selected",
            "github.com/acme/orbit reachable",
            "metadata=read: read",
            "contents=write: write",
            "pull_requests=write: write",
            "checks=read: read",
            "statuses=read: read",
            "actions=write: write",
            "issues=write: write",
            "workflows=write: none optional",
        ] {
            assert!(
                healthy.message.contains(expected),
                "missing {expected:?} in:\n{}",
                healthy.message
            );
        }
        assert_eq!(
            api.requests(),
            vec![
                "GET /app".to_string(),
                "POST /app/installations/99/access_tokens".to_string(),
            ]
        );
        assert_eq!(
            fs::read_to_string(&calls_path).expect("gh calls").trim(),
            "api repos/acme/orbit --silent"
        );
        let gh_vars: HashMap<String, String> = fs::read_to_string(&env_path)
            .expect("gh env")
            .lines()
            .filter_map(|line| {
                line.split_once('=')
                    .map(|(k, v)| (k.to_string(), v.to_string()))
            })
            .collect();
        assert_eq!(
            gh_vars.get("GH_TOKEN").map(String::as_str),
            Some("ghs_fixture_doctor_token"),
            "{gh_vars:?}"
        );
        assert_eq!(
            gh_vars.get("GH_HOST").map(String::as_str),
            Some("github.com"),
            "{gh_vars:?}"
        );
        for forbidden in ["GITHUB_TOKEN", "GH_CONFIG_DIR"] {
            assert!(!gh_vars.contains_key(forbidden), "unexpected {forbidden}");
        }

        // 2. Missing required grant (`checks`) -> Warning while repo stays reachable.
        let mut partial = required_grants();
        partial.remove("checks");
        api.set_permissions(partial);
        let missing_grant = run_app_doctor();
        assert_eq!(
            missing_grant.status,
            WorkspaceDoctorStatus::Warning,
            "{}",
            missing_grant.message
        );
        assert!(
            missing_grant
                .message
                .contains("github.com/acme/orbit reachable")
                && missing_grant.message.contains("checks=read: none"),
            "{}",
            missing_grant.message
        );
        assert!(missing_grant.remediation.is_some(), "{missing_grant:?}");

        // 3. Required grants restored, repository unreachable (HTTP 404) -> Warning.
        api.set_permissions(required_grants());
        fs::write(&unreachable_flag, "").expect("mark repo unreachable");
        let unreachable = run_app_doctor();
        assert_eq!(
            unreachable.status,
            WorkspaceDoctorStatus::Warning,
            "{}",
            unreachable.message
        );
        assert!(
            unreachable
                .message
                .contains("github.com/acme/orbit access unverified (not found"),
            "{}",
            unreachable.message
        );
        assert!(unreachable.remediation.is_some(), "{unreachable:?}");
    }
}

use orbit_core::app::doctor::{
    WorkspaceDoctorResult, WorkspaceDoctorStatus, doctor_report_probes, remove_retired_graph_state,
    remove_stale_lock_files,
};
use orbit_core::app::task;
use orbit_core::app::task::{TaskAddParams, TaskUpdateParams};
use orbit_core::runtime::Run;
use orbit_types::task::{TaskRelation, TaskRelationType};
use std::fs;

const FOREIGN_TARGET: &str = "ZZZ-00001";

const ADR_TARGET: &str = "ADR-0001";

fn workspace_runtime(temp: &tempfile::TempDir) -> Run {
    let global_root = temp.path().join("global");
    let workspace_root = temp.path().join("repo").join(".orbit");
    fs::create_dir_all(&global_root).expect("create global root");
    fs::create_dir_all(&workspace_root).expect("create workspace root");
    orbit_core::composition::from_roots(&global_root, &workspace_root).expect("build runtime")
}

fn relation(relation_type: TaskRelationType, target: &str) -> TaskRelation {
    TaskRelation {
        relation_type,
        target: target.to_string(),
        regression: None,
    }
}

fn allowed_relations() -> Vec<TaskRelation> {
    vec![
        relation(TaskRelationType::RelatedTo, FOREIGN_TARGET),
        relation(TaskRelationType::Produces, ADR_TARGET),
    ]
}

fn add_task(runtime: &Run, title: &str, relations: Vec<TaskRelation>) -> String {
    task::add_task(
        runtime,
        TaskAddParams {
            title: title.to_string(),
            description: "Relation audit fixture.".to_string(),
            acceptance_criteria: vec!["Doctor reports unresolved edges.".to_string()],
            plan: "Audit canonical relations.".to_string(),
            relations,
            ..Default::default()
        },
    )
    .expect("add task")
    .id
}

fn audit(runtime: &Run, workspace_id: &str) -> Vec<(String, String, String, bool)> {
    orbit_core::migrate::task_bundle::audit_dangling_relations(runtime.base(), Some(workspace_id))
        .expect("audit relations")
        .dangling
        .into_iter()
        .map(|edge| {
            (
                edge.source_task_id,
                edge.relation_type,
                edge.target_task_id,
                edge.indexed,
            )
        })
        .collect()
}

fn task_relations_row(runtime: &Run) -> WorkspaceDoctorResult {
    let mut rows = doctor_report_probes()
        .find(|probe| probe.name == "task-relations")
        .expect("task-relations probe")
        .run(
            runtime,
            &orbit_common::Env::default(),
            false,
            orbit_cmd::doctor_host().as_ref(),
        );
    assert_eq!(rows.len(), 1, "{rows:?}");
    rows.remove(0)
}

/// ORB-14181: the live edge whose generated relation row was gone made the
/// index-only audit report `task-relations` healthy while every rebuild
/// failed on it. The canonical bundle is the authority.
fn task_relations_reports_a_canonical_dangling_edge_the_index_lost() {
    let temp = tempfile::tempdir().expect("tempdir");
    let runtime = workspace_runtime(&temp);
    let target = add_task(&runtime, "Retired provenance", Vec::new());
    let mut relations = allowed_relations();
    relations.push(relation(TaskRelationType::SpawnedFrom, &target));
    let source = add_task(&runtime, "Spawned", relations);
    task::delete_task(runtime.stored(), &target).expect("delete target");
    let workspace_id = runtime.base().workspace_id().expect("workspace id");

    // Deleting the target drops the generated rows that named it, so the
    // edge survives only in the source's canonical bundle.
    assert_eq!(
        audit(&runtime, &workspace_id),
        vec![(
            source.clone(),
            "spawned_from".to_string(),
            target.clone(),
            false
        )],
        "an edge missing from the generated index is still reported, and marked"
    );

    let row = task_relations_row(&runtime);
    assert_eq!(
        row.status,
        WorkspaceDoctorStatus::Warning,
        "{}",
        row.message
    );
    for named in [&source, &target, "spawned_from"] {
        assert!(row.message.contains(named), "{named}: {}", row.message);
    }
    for allowed in [FOREIGN_TARGET, ADR_TARGET] {
        assert!(!row.message.contains(allowed), "{allowed}: {}", row.message);
    }
    assert!(row.remediation.is_some());

    task::update_task_as_human(
        &runtime,
        &source,
        TaskUpdateParams {
            relations: Some(allowed_relations()),
            ..Default::default()
        },
        "operator".to_string(),
    )
    .expect("drop the dangling edge");
    assert!(audit(&runtime, &workspace_id).is_empty());
    assert_eq!(
        task_relations_row(&runtime).status,
        WorkspaceDoctorStatus::Ok
    );
}

/// A writer paused between its envelope rewrite and `pending.finish()` holds
/// the only bundle with a dangling edge. The audit cannot read it, so the row
/// must warn that the audit is incomplete (and still name an edge it did
/// find) rather than report an empty result as healthy, and it must leave
/// the writer's journal alone.
fn task_relations_probe_warns_when_a_pending_writer_hides_the_dangling_source() {
    let temp = tempfile::tempdir().expect("tempdir");
    let runtime = workspace_runtime(&temp);
    let target = add_task(&runtime, "Retired provenance", Vec::new());
    let mut relations = allowed_relations();
    relations.push(relation(TaskRelationType::SpawnedFrom, &target));
    let source = add_task(&runtime, "Spawned", relations);
    task::delete_task(runtime.stored(), &target).expect("delete target");
    let workspace_id = runtime.base().workspace_id().expect("workspace id");
    let bundle = orbit_cmd::task_store_partition_path(&temp.path().join("global"), &workspace_id)
        .join(&source);
    let pending = bundle.join(".pending-write.yaml");

    let (paused_tx, paused_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let timeout = std::time::Duration::from_secs(10);
    std::thread::scope(|scope| {
        let runtime = &runtime;
        let source = &source;
        let bundle = bundle.clone();
        let writer = scope.spawn(move || {
            orbit_core::test_support::fixture_store::test_support::pause_next_pending_write_finish(
                bundle,
                move || {
                    paused_tx.send(()).expect("signal the paused writer");
                    release_rx
                        .recv_timeout(timeout)
                        .expect("release pending.finish()");
                },
            );
            task::update_task_as_human(
                runtime,
                source,
                TaskUpdateParams {
                    status: Some(orbit_types::task::TaskStatus::InProgress),
                    comment: Some("Paused write.".to_string()),
                    ..Default::default()
                },
                "operator".to_string(),
            )
            .expect("history write");
        });
        paused_rx
            .recv_timeout(timeout)
            .expect("writer paused after rewriting the envelope");
        assert!(pending.is_file(), "the writer's journal is still pending");

        let row = task_relations_row(runtime);
        assert_eq!(
            row.status,
            WorkspaceDoctorStatus::Warning,
            "{}",
            row.message
        );
        assert!(
            row.message.contains("audit incomplete") && row.message.contains(source.as_str()),
            "{}",
            row.message
        );
        assert!(row.remediation.is_some(), "{row:?}");
        assert!(pending.is_file(), "the probe must not settle the journal");

        release_tx.send(()).expect("allow pending.finish()");
        writer.join().expect("join writer");
    });
    assert!(!pending.exists());

    let row = task_relations_row(&runtime);
    assert_eq!(row.status, WorkspaceDoctorStatus::Warning, "{row:?}");
    assert!(
        row.message.contains(&source) && row.message.contains("spawned_from"),
        "{}",
        row.message
    );
    assert!(!row.message.contains("audit incomplete"), "{}", row.message);
}

/// STD-01 §R31: the relation audit observes the registry. One that is gone
/// is reported with its setup step, never recreated by the report.
fn task_relations_probe_reports_a_missing_registry_without_creating_it() {
    let temp = tempfile::tempdir().expect("tempdir");
    let runtime = workspace_runtime(&temp);
    let tasks = temp.path().join("global").join("tasks");
    let registry = tasks.join("index.sqlite");
    assert!(
        registry.is_file(),
        "opening the runtime creates the registry"
    );
    for suffix in ["", "-wal", "-shm"] {
        let _ = fs::remove_file(tasks.join(format!("index.sqlite{suffix}")));
    }
    let row = task_relations_row(&runtime);
    assert_eq!(
        row.status,
        WorkspaceDoctorStatus::Warning,
        "{}",
        row.message
    );
    assert!(
        row.message.contains("cannot audit task relations"),
        "{}",
        row.message
    );
    assert!(row.remediation.is_some(), "{row:?}");
    assert!(!registry.exists(), "the audit must not create the registry");
}

fn task_relations_probe_reports_corrupt_bundle_without_registry_setup_advice() {
    let temp = tempfile::tempdir().expect("tempdir");
    let runtime = workspace_runtime(&temp);
    let task = add_task(&runtime, "Corrupt bundle", Vec::new());
    let workspace_id = runtime.base().workspace_id().expect("workspace id");
    let envelope = orbit_cmd::task_store_partition_path(&temp.path().join("global"), &workspace_id)
        .join(task)
        .join("task.yaml");
    fs::write(&envelope, "schemaVersion: [\n").expect("corrupt envelope");

    let row = task_relations_row(&runtime);
    assert_eq!(row.status, WorkspaceDoctorStatus::Warning, "{row:?}");
    assert!(row.message.contains("task.yaml"), "{row:?}");
    assert!(
        !row.remediation
            .as_deref()
            .unwrap_or_default()
            .contains("orbit task list"),
        "{row:?}"
    );
}

#[cfg(unix)]
fn retired_graph_cleanup_unlinks_boundaries_without_following_them() {
    let temp = tempfile::tempdir().expect("tempdir");
    let global_root = temp.path().join("global");
    let shared_root = temp.path().join("main").join(".orbit");
    let local_root = temp.path().join("worktree").join(".orbit");
    for root in [&global_root, &shared_root, &local_root] {
        fs::create_dir_all(root).expect("create runtime root");
    }
    let runtime = orbit_core::composition::from_resolved_roots(
        &orbit_common::Env::capture(),
        &global_root,
        &shared_root,
        &local_root,
    )
    .expect("build split-root runtime");
    let outside = temp.path().join("outside");
    fs::create_dir_all(&outside).expect("create outside");
    let outside_marker = outside.join("keep.db");
    fs::write(&outside_marker, b"keep").expect("write outside marker");
    let local_graph = runtime.base().local_root().join("graph");
    let shared_graph = runtime.base().shared_root().join("knowledge/graph");
    fs::create_dir_all(shared_graph.parent().expect("knowledge parent"))
        .expect("create knowledge parent");
    std::os::unix::fs::symlink(&outside, &local_graph).expect("link local graph");
    std::os::unix::fs::symlink(&outside, &shared_graph).expect("link shared graph");

    assert_eq!(
        remove_retired_graph_state(&runtime.base().local_root(), &runtime.base().shared_root())
            .expect("remove graph links"),
        2
    );
    assert!(
        outside_marker.exists(),
        "cleanup must not follow graph symlinks"
    );
    assert!(fs::symlink_metadata(local_graph).is_err());
    assert!(fs::symlink_metadata(shared_graph).is_err());
}

#[cfg(unix)]
fn cleanup_preserves_a_lock_held_by_a_live_process() {
    use std::os::unix::io::AsRawFd;

    let temp = tempfile::tempdir().expect("tempdir");
    let runtime = workspace_runtime(&temp);
    let lock_path = runtime.base().paths().state_dir.join(".held-op.lock");
    fs::create_dir_all(lock_path.parent().expect("lock dir")).expect("create lock dir");
    // The recorded holder has exited, so only the held lock keeps the file.
    let mut holder = std::process::Command::new("true")
        .spawn()
        .expect("spawn child");
    let pid = holder.id();
    holder.wait().expect("reap child");
    fs::write(
        &lock_path,
        serde_json::json!({
            "pid": pid,
            "acquired_at": chrono::Utc::now().to_rfc3339(),
            "label": "stale metadata",
        })
        .to_string(),
    )
    .expect("write lock file");

    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&lock_path)
        .expect("open lock file");
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    assert_eq!(rc, 0, "hold lock: {}", std::io::Error::last_os_error());

    assert_eq!(
        remove_stale_lock_files(runtime.base().paths()).expect("clean stale locks"),
        0
    );
    assert!(lock_path.exists(), "a held lock file must remain");
    drop(file);
}

/// A host without a verified browser kit must not leave its `ui` backlog
/// waiting unexplained: doctor warns, naming the waiting task and the install
/// command. A topical tag such as `dashboard` waits for nothing.
fn browser_kit_backlog_warns_while_ui_tasks_wait_for_this_hosts_kit() {
    let temp = tempfile::tempdir().expect("tempdir");
    let kit_home = temp.path().join("kit-home");
    fs::create_dir_all(&kit_home).expect("create kit home");
    let runtime = orbit_core::runtime::with_browser_kit_home(workspace_runtime(&temp), &kit_home);
    let backlog = |title: &str, tag: &str| {
        let file = format!("{title}.txt");
        fs::write(runtime.base().paths().repo_root.join(&file), "fixture\n").expect("context file");
        task::add_task(
            &runtime,
            TaskAddParams {
                title: title.to_string(),
                description: "Browser-kit routing fixture.".to_string(),
                acceptance_criteria: vec!["Doctor names the wait.".to_string()],
                plan: "Render the change.".to_string(),
                tags: vec![tag.to_string()],
                complexity: orbit_types::task::TaskComplexity::Medium,
                context_files: vec![format!("file:{file}")],
                status: Some(orbit_types::task::TaskStatus::Backlog),
                ..Default::default()
            },
        )
        .expect("add task")
        .id
    };
    let ui = backlog("ui", "ui");
    let topical = backlog("topical", "dashboard");

    let rows = doctor_report_probes()
        .find(|probe| probe.name == "browser-kit")
        .expect("browser-kit probe")
        .run(
            &runtime,
            &orbit_common::Env::capture(),
            false,
            orbit_cmd::doctor_host().as_ref(),
        );
    let warning = rows
        .iter()
        .find(|row| row.check_name == "browser-kit-backlog")
        .unwrap_or_else(|| panic!("no backlog row: {rows:?}"));
    assert_eq!(
        warning.status,
        WorkspaceDoctorStatus::Warning,
        "{warning:?}"
    );
    assert!(warning.message.contains(&ui), "{warning:?}");
    assert!(!warning.message.contains(&topical), "{warning:?}");
    assert!(
        warning
            .remediation
            .as_deref()
            .is_some_and(|fix| fix.contains("`orbit config browser-kit install`")),
        "{warning:?}"
    );
}

fn standing_drain_probe_row(runtime: &Run) -> WorkspaceDoctorResult {
    let mut rows = doctor_report_probes()
        .find(|probe| probe.name == "standing-drain")
        .expect("standing-drain probe")
        .run(
            runtime,
            &orbit_common::Env::default(),
            false,
            orbit_cmd::doctor_host().as_ref(),
        );
    assert_eq!(rows.len(), 1, "{rows:?}");
    rows.remove(0)
}

/// ORB-26041: a `drain_intents` row this binary cannot read (an intent token
/// a newer binary wrote) made `standing-drain` report `ok`. An unreadable
/// intent is a warning, never a healthy row.
fn standing_drain_warns_when_the_drain_intent_row_is_unreadable() {
    let temp = tempfile::tempdir().expect("tempdir");
    let runtime = workspace_runtime(&temp);
    let workspace_id = runtime.base().workspace_id().expect("workspace id");
    // No Orbit surface can record an unknown token, so the row is written
    // directly, the way a newer binary would have written it.
    let store = rusqlite::Connection::open(runtime.base().global_root().join("orbit.db"))
        .expect("open host store");
    store
        .execute(
            "INSERT INTO drain_intents (workspace_id, intent, actor, source, reason, updated_at) \
             VALUES (?1, 'hibernate', 'operator', 'cli', NULL, '2026-11-19T00:00:00Z')",
            rusqlite::params![workspace_id],
        )
        .expect("write an intent token this binary does not know");
    drop(store);

    let row = standing_drain_probe_row(&runtime);
    assert_eq!(
        row.status,
        WorkspaceDoctorStatus::Warning,
        "{}",
        row.message
    );
}

#[cfg(target_os = "macos")]
fn claude_worker_token_checks_routed_crews_at_any_effort() {
    for (case, workflow_config) in [
        ("default_crew", "default_crew = \"claude@high\"\n"),
        (
            "complexity_pool",
            "default_crew = \"other\"\nlow_complexity_crews = [\"claude@high\"]\n",
        ),
        (
            "auto_effort_complexity_pool",
            "default_crew = \"other\"\nlow_complexity_crews = [\"claude@auto\"]\n\n\
             [[workflow.auto_effort.bands.claude]]\neffort = \"low\"\n\
             complexity = [\"low\"]\n\n\
             [[workflow.auto_effort.bands.claude]]\neffort = \"high\"\n\
             complexity = [\"hard\", \"xhard\"]\n",
        ),
    ] {
        let temp = tempfile::tempdir().expect("tempdir");
        let global_root = temp.path().join("global");
        let workspace_root = temp.path().join("repo").join(".orbit");
        fs::create_dir_all(&global_root).expect("create global root");
        fs::create_dir_all(&workspace_root).expect("create workspace root");
        fs::write(
            workspace_root.join("config.toml"),
            format!(
                "[crews.claude]\nprovider = \"claude\"\nmodel = \"claude-opus-4-6\"\n\n\
                 [crews.other]\nprovider = \"codex\"\nmodel = \"test\"\n\n\
                 [workflow]\n{workflow_config}"
            ),
        )
        .expect("write config");
        let runtime = orbit_core::composition::from_roots(&global_root, &workspace_root)
            .expect("build runtime");
        let mut rows = doctor_report_probes()
            .find(|probe| probe.name == "claude-worker-token")
            .expect("claude-worker-token probe")
            .run(
                &runtime,
                &orbit_common::Env::default(),
                false,
                orbit_cmd::doctor_host().as_ref(),
            );
        assert_eq!(rows.len(), 1, "{case}: {rows:?}");
        let row = rows.remove(0);
        assert_eq!(
            row.status,
            WorkspaceDoctorStatus::Warning,
            "{case}: {}",
            row.message
        );
        assert!(
            row.message.contains("CLAUDE_CODE_OAUTH_TOKEN"),
            "{case}: {}",
            row.message
        );
        assert!(
            row.remediation
                .as_deref()
                .is_some_and(|text| !text.trim().is_empty()),
            "{case}: {row:?}"
        );
    }
}

#[test]
fn doctor_runtime_contracts() {
    if crate::isolated_test::run_in_child("doctor_runtime::doctor_runtime_contracts") {
        return;
    }
    for (name, check) in [
        (
            "task_relations_reports_a_canonical_dangling_edge_the_index_lost",
            task_relations_reports_a_canonical_dangling_edge_the_index_lost as fn(),
        ),
        (
            "task_relations_probe_warns_when_a_pending_writer_hides_the_dangling_source",
            task_relations_probe_warns_when_a_pending_writer_hides_the_dangling_source as fn(),
        ),
        (
            "task_relations_probe_reports_a_missing_registry_without_creating_it",
            task_relations_probe_reports_a_missing_registry_without_creating_it as fn(),
        ),
        (
            "task_relations_probe_reports_corrupt_bundle_without_registry_setup_advice",
            task_relations_probe_reports_corrupt_bundle_without_registry_setup_advice as fn(),
        ),
        (
            "browser_kit_backlog_warns_while_ui_tasks_wait_for_this_hosts_kit",
            browser_kit_backlog_warns_while_ui_tasks_wait_for_this_hosts_kit as fn(),
        ),
        (
            "standing_drain_warns_when_the_drain_intent_row_is_unreadable",
            standing_drain_warns_when_the_drain_intent_row_is_unreadable as fn(),
        ),
        #[cfg(target_os = "macos")]
        (
            "claude_worker_token_checks_routed_crews_at_any_effort",
            claude_worker_token_checks_routed_crews_at_any_effort as fn(),
        ),
        #[cfg(unix)]
        (
            "retired_graph_cleanup_unlinks_boundaries_without_following_them",
            retired_graph_cleanup_unlinks_boundaries_without_following_them as fn(),
        ),
        #[cfg(unix)]
        (
            "cleanup_preserves_a_lock_held_by_a_live_process",
            cleanup_preserves_a_lock_held_by_a_live_process as fn(),
        ),
        #[cfg(unix)]
        (
            "github_app_doctor_reports_installation_grants_and_repo_reachability",
            github_app_doctor::github_app_doctor_reports_installation_grants_and_repo_reachability
                as fn(),
        ),
    ] {
        tracing::info!(case = name, "CLI contract row");
        check();
    }
}
