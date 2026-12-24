//! `GET /api/doctor`: the `orbit doctor` report for the selected workspace,
//! read-only and cached.

use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::support::{Fixture, isolated, json_ok};

const DOCTOR: &str = "/api/doctor?workspace=ws_http_fixture";

#[cfg(unix)]
#[test]
fn doctor_checks_a_shared_data_root_after_ineligible_and_failed_sharers() {
    isolated(
        "doctor::doctor_checks_a_shared_data_root_after_ineligible_and_failed_sharers",
        || {
            use orbit_registry::workspace_registry::{
                load_registry_from, registry_path_for, save_registry_to,
            };
            use orbit_types::workflow::JobRunState;
            use orbit_types::workspace::WorkspaceCheckout;

            let fixture = Fixture::new();
            let registry_path = registry_path_for(&fixture.global);
            let mut registry = load_registry_from(&registry_path).unwrap();
            let selected = registry.workspaces[0].clone();
            let no_data = fixture.path("without-data");
            let bad_binding = fixture.path("bad-binding");
            for repo in [fixture.path("repo"), no_data.clone(), bad_binding.clone()] {
                fs::create_dir_all(&repo).unwrap();
                assert!(
                    crate::git_test_support::command()
                        .current_dir(repo)
                        .args(["init", "--quiet"])
                        .status()
                        .unwrap()
                        .success()
                );
            }
            let no_git = fixture.path("without-git");
            fs::create_dir_all(no_git.join(".orbit")).unwrap();
            for (name, repo, data) in [
                ("without-data", no_data.clone(), no_data.join(".orbit")),
                ("without-git", no_git.clone(), no_git.join(".orbit")),
                ("bad-binding", bad_binding, fixture.work.clone()),
                ("missing", fixture.path("missing"), fixture.work.clone()),
            ] {
                let mut workspace = selected.clone();
                workspace.id = format!("ws_{name}");
                workspace.name = name.into();
                if name == "bad-binding" {
                    workspace.base_branch = "invalid branch".into();
                }
                registry.checkouts.insert(
                    0,
                    WorkspaceCheckout::owner(workspace.id.clone(), repo, data),
                );
                registry.workspaces.push(workspace);
            }
            save_registry_to(&registry, &registry_path).unwrap();
            fixture.seed_run("jrun-doctor-convergence", "fixture", JobRunState::Pending);

            {
                let server = fixture.server(false);
                let body = json_ok(server.get(DOCTOR));
                let convergence = row(body["checks"].as_array().unwrap(), "workspace-convergence");
                assert_eq!(convergence["status"], "warning", "{convergence}");
                let (pending, failed) = convergence["message"]
                    .as_str()
                    .unwrap()
                    .split_once("; ")
                    .unwrap_or_else(|| {
                        panic!("expected pending and failed checkouts: {convergence}")
                    });
                assert!(pending.starts_with("1 of 2 "), "{convergence}");
                assert!(pending.ends_with(": fixture"), "{convergence}");
                assert!(
                    failed.starts_with("cannot inspect bad-binding:"),
                    "{convergence}"
                );
            }

            fs::remove_file(fixture.global.join("config.toml")).unwrap();
            let server = fixture.server(false);
            let body = json_ok(server.get(DOCTOR));
            let convergence = row(body["checks"].as_array().unwrap(), "workspace-convergence");
            assert_eq!(convergence["status"], "skipped", "{convergence}");
            assert_eq!(convergence["remediation"], "Run `orbit init`.");
        },
    );
}

/// The dashboard rows are the CLI's rows: same checks in the same order, the
/// same fields and the same verdicts, with each failing check's full message
/// and remediation.
#[cfg(unix)]
#[test]
fn doctor_returns_the_cli_report_rows_with_remediation() {
    isolated(
        "doctor::doctor_returns_the_cli_report_rows_with_remediation",
        || {
            let fixture = Fixture::new();
            init_remoteless_repo(&fixture.path("repo"));
            // A forced warning: a lock file whose recorded holder is dead.
            let lock = plant_stale_lock(&fixture);
            let server = fixture.server(false);

            let body = json_ok(server.get(DOCTOR));
            let checks = body["checks"].as_array().expect("doctor rows");
            let expected = orbit_core::app::doctor::run_doctor_report(
                &fixture.runtime,
                &orbit_common::EnvSnapshot::capture(),
                false,
                orbit_cmd::doctor_host().as_ref(),
            )
            .iter()
            .map(orbit_core::app::doctor::doctor_row_json)
            .collect::<Vec<_>>();

            assert_eq!(
                names(checks),
                names(&expected),
                "the dashboard runs the same checks, in the same order, as `orbit doctor`"
            );
            let fields = ["check", "duration_ms", "message", "remediation", "status"]
                .into_iter()
                .collect::<BTreeSet<_>>();
            for (row, cli) in checks.iter().zip(&expected) {
                let keys = row
                    .as_object()
                    .unwrap()
                    .keys()
                    .map(String::as_str)
                    .collect::<BTreeSet<_>>();
                assert_eq!(keys, fields, "{row}");
                assert!(row["duration_ms"].is_u64(), "{row}");
                assert_eq!(row["status"], cli["status"], "{row} vs {cli}");
                assert_eq!(row["remediation"], cli["remediation"], "{row} vs {cli}");
                // Free space moves between the two runs; every other message is stable.
                if row["check"] != "disk-space" {
                    assert_eq!(row["message"], cli["message"], "{row} vs {cli}");
                }
            }

            // No `origin`: the github-auth probes never run, so the parity
            // above compares two skipped rows and no GitHub request is sent.
            let github = row(checks, "github-auth");
            assert_eq!(github["status"], "skipped", "{github}");
            assert!(
                github["message"]
                    .as_str()
                    .unwrap()
                    .contains("no `origin` remote"),
                "{github}"
            );

            let stale = row(checks, "stale-locks");
            assert_eq!(stale["status"], "warning", "{stale}");
            assert!(
                stale["message"]
                    .as_str()
                    .unwrap()
                    .contains(&lock.display().to_string()),
                "the full message names the lock: {stale}"
            );
            assert_eq!(
                stale["remediation"],
                "Run `orbit doctor --fix-stale-locks`."
            );
            // The fixture seeds no executor definitions, so a routed crew's
            // provider row fails.
            assert!(
                checks.iter().any(|row| row["status"] == "error"
                    && row["check"].as_str().unwrap().starts_with("provider:")),
                "{body}"
            );
            for failing in checks
                .iter()
                .filter(|row| row["status"] == "error" || row["status"] == "warning")
            {
                assert!(
                    failing["remediation"]
                        .as_str()
                        .is_some_and(|text| !text.trim().is_empty()),
                    "a failing check carries its remediation: {failing}"
                );
            }

            let count = |status: &str| checks.iter().filter(|row| row["status"] == status).count();
            assert_eq!(body["failures"], json!(count("error")));
            assert_eq!(body["warnings"], json!(count("warning")));
            assert!(body["ran_at"].is_string(), "{body}");
            assert!(body["duration_ms"].is_u64(), "{body}");
        },
    );
}

/// The OS can refuse a doctor worker thread. The report must still hold every
/// check, in the same order, instead of unwinding the request.
#[cfg(unix)]
#[test]
fn doctor_report_is_complete_and_ordered_when_workers_cannot_start() {
    isolated(
        "doctor::doctor_report_is_complete_and_ordered_when_workers_cannot_start",
        || {
            let fixture = Fixture::new();
            let expected = orbit_core::app::doctor::run_doctor_report(
                &fixture.runtime,
                &orbit_common::EnvSnapshot::capture(),
                false,
                orbit_cmd::doctor_host().as_ref(),
            )
            .iter()
            .map(|row| row.check_name.clone())
            .collect::<Vec<_>>();

            let refusal = orbit_core::app::doctor::DoctorWorkerSpawnRefusal::install();
            let degraded = orbit_core::app::doctor::run_doctor_report(
                &fixture.runtime,
                &orbit_common::EnvSnapshot::capture(),
                false,
                orbit_cmd::doctor_host().as_ref(),
            )
            .iter()
            .map(|row| row.check_name.clone())
            .collect::<Vec<_>>();
            assert!(refusal.refused() > 0, "the spawn failure must be exercised");
            assert_eq!(degraded, expected);
        },
    );
}

/// The permission repair still visits every eligible directory when the OS
/// refuses its scan workers, and leaves excluded target directories alone.
#[cfg(unix)]
#[test]
fn permission_repair_visits_the_same_directories_when_workers_cannot_start() {
    use std::os::unix::fs::PermissionsExt;

    use orbit_core::app::doctor::repair_state_directory_permissions;

    isolated(
        "doctor::permission_repair_visits_the_same_directories_when_workers_cannot_start",
        || {
            let prepare = |fixture: &Fixture| {
                let wide = fixture.global.join("tasks/workspaces/worker-spawn-refusal");
                let mut eligible = Vec::new();
                for index in 0..70 {
                    let child = wide.join(format!("ORB-{index:05}"));
                    let nested = child.join("artifacts");
                    fs::create_dir_all(&nested).expect("child directories");
                    let writable = index % 7 == 0;
                    for directory in [&child, &nested] {
                        let mode = if writable { 0o777 } else { 0o700 };
                        fs::set_permissions(directory, fs::Permissions::from_mode(mode))
                            .expect("pin directory mode");
                        if writable {
                            eligible.push(directory.to_path_buf());
                        }
                    }
                }
                let excluded = wide.join("ORB-00040/target");
                fs::create_dir_all(&excluded).expect("excluded target");
                fs::set_permissions(&excluded, fs::Permissions::from_mode(0o777))
                    .expect("pin excluded mode");
                (eligible, excluded)
            };

            let ordinary = Fixture::new();
            let (ordinary_eligible, ordinary_excluded) = prepare(&ordinary);
            let ordinary_repaired = repair_state_directory_permissions(&ordinary.runtime)
                .expect("ordinary permission repair");
            assert_eq!(ordinary_eligible.len(), 20);
            assert!(ordinary_repaired >= ordinary_eligible.len());
            for path in &ordinary_eligible {
                assert_eq!(
                    fs::metadata(path)
                        .expect("repaired directory")
                        .permissions()
                        .mode()
                        & 0o777,
                    0o700,
                    "ordinary repair tightens {path:?}"
                );
            }
            assert_eq!(
                fs::metadata(&ordinary_excluded)
                    .expect("excluded target")
                    .permissions()
                    .mode()
                    & 0o777,
                0o777
            );

            let refused = Fixture::new();
            let (refused_eligible, refused_excluded) = prepare(&refused);
            let refusal = orbit_core::app::doctor::DoctorWorkerSpawnRefusal::install();
            let repaired = repair_state_directory_permissions(&refused.runtime)
                .expect("repair falls back to the calling thread");
            assert!(refusal.refused() > 0, "the spawn failure must be exercised");
            assert_eq!(repaired, ordinary_repaired);
            let relative_eligible = |root: &std::path::Path, paths: &[PathBuf]| {
                paths
                    .iter()
                    .map(|path| {
                        path.strip_prefix(root)
                            .expect("fixture-relative path")
                            .to_path_buf()
                    })
                    .collect::<Vec<_>>()
            };
            assert_eq!(
                relative_eligible(&refused.global, &refused_eligible),
                relative_eligible(&ordinary.global, &ordinary_eligible)
            );
            for path in &refused_eligible {
                assert_eq!(
                    fs::metadata(path)
                        .expect("repaired directory")
                        .permissions()
                        .mode()
                        & 0o777,
                    0o700,
                    "fallback repair tightens {path:?}"
                );
            }
            assert_eq!(
                fs::metadata(&refused_excluded)
                    .expect("excluded target")
                    .permissions()
                    .mode()
                    & 0o777,
                0o777
            );
        },
    );
}

/// The poll's peek never runs doctor; a plain read reuses the last report;
/// only an explicit refresh runs it again.
#[test]
fn doctor_runs_on_demand_and_serves_the_cached_report_with_its_age() {
    isolated(
        "doctor::doctor_runs_on_demand_and_serves_the_cached_report_with_its_age",
        || {
            let fixture = Fixture::new();
            let server = fixture.server(false);

            let peek = json_ok(server.get(&format!("{DOCTOR}&cached=true")));
            assert_eq!(peek["checks"], Value::Null, "a peek never runs doctor");
            assert_eq!(peek["ran_at"], Value::Null);

            let first = json_ok(server.get(DOCTOR));
            assert!(first["checks"].is_array(), "{first}");
            std::thread::sleep(Duration::from_millis(50));

            let reused = json_ok(server.get(DOCTOR));
            assert_eq!(reused["ran_at"], first["ran_at"], "a plain read reuses");
            assert!(
                reused["age_ms"].as_u64().unwrap() >= 50,
                "a reused report reports its age: {reused}"
            );
            let peeked = json_ok(server.get(&format!("{DOCTOR}&cached=true")));
            assert_eq!(peeked["ran_at"], first["ran_at"]);

            let refreshed = json_ok(server.get(&format!("{DOCTOR}&refresh=true")));
            assert_ne!(refreshed["ran_at"], first["ran_at"], "refresh runs again");
            assert!(
                refreshed["age_ms"].as_u64().unwrap() < reused["age_ms"].as_u64().unwrap(),
                "{refreshed}"
            );
            assert_eq!(
                json_ok(server.get(DOCTOR))["ran_at"],
                refreshed["ran_at"],
                "later reads serve the refreshed report"
            );
        },
    );
}

/// No dashboard request can reach a doctor repair or `--deep`: repair and
/// depth parameters are refused, other methods are not routed, and a stale
/// lock the report flags survives every attempt.
#[cfg(unix)]
#[test]
fn no_dashboard_request_runs_a_doctor_repair() {
    isolated("doctor::no_dashboard_request_runs_a_doctor_repair", || {
        let fixture = Fixture::new();
        let lock = plant_stale_lock(&fixture);
        let holder = fs::read_to_string(&lock).unwrap();
        let server = fixture.server(true);

        for flag in [
            "fix_stale_locks",
            "fix-stale-locks",
            "fix_stale_task_locks",
            "fix_stale_artifacts",
            "fix_orphan_task_stores",
            "fix_automation_pins",
            "remove_graph",
            "confirm",
            "deep",
            "fix",
        ] {
            let response = server.get(&format!("{DOCTOR}&refresh=true&{flag}=true"));
            assert_eq!(response.status().as_u16(), 400, "{flag} must be refused");
            let refusal: Value = response.json().unwrap();
            assert!(
                refusal["error"]
                    .as_str()
                    .is_some_and(|error| error.contains(flag)),
                "the refusal names the parameter: {refusal}"
            );
        }
        for method in ["POST", "PUT", "PATCH", "DELETE"] {
            let response = server
                .request(method, DOCTOR)
                .header("origin", &server.origin)
                .json(&json!({"fix_stale_locks": true, "confirm": true, "deep": true}))
                .send()
                .unwrap();
            assert_eq!(response.status().as_u16(), 405, "{method} /api/doctor");
        }

        let body = json_ok(server.get(&format!("{DOCTOR}&refresh=true")));
        let checks = body["checks"].as_array().unwrap();
        let stale = row(checks, "stale-locks");
        assert_eq!(stale["status"], "warning", "{stale}");
        assert_eq!(
            stale["remediation"], "Run `orbit doctor --fix-stale-locks`.",
            "the repair is offered as a CLI command, not run"
        );
        assert!(
            !checks
                .iter()
                .any(|row| row["check"].as_str().unwrap().starts_with("fix-")),
            "no repair row: {body}"
        );
        assert_eq!(
            fs::read_to_string(&lock).unwrap(),
            holder,
            "the dead holder record survives every dashboard request"
        );
    });
}

fn names(rows: &[Value]) -> Vec<&str> {
    rows.iter()
        .map(|row| row["check"].as_str().unwrap())
        .collect()
}

fn row<'a>(rows: &'a [Value], check: &str) -> &'a Value {
    rows.iter()
        .find(|row| row["check"] == check)
        .unwrap_or_else(|| panic!("no {check} row"))
}

/// Make `path` a Git repository with no remote. Its own `.git` ends Git's
/// upward search at the fixture: under a nested TMPDIR, a plain directory
/// would discover the enclosing checkout and its `origin`. A process-wide
/// `GIT_CEILING_DIRECTORIES` would not reach the github-auth probe, which
/// clears its environment before its `git` call.
#[cfg(unix)]
fn init_remoteless_repo(path: &Path) {
    assert!(
        crate::git_test_support::command()
            .current_dir(path)
            .args(["init", "--quiet"])
            .status()
            .unwrap()
            .success()
    );
}

/// A lock file whose holder record names a process that has exited.
#[cfg(unix)]
fn plant_stale_lock(fixture: &Fixture) -> PathBuf {
    let mut child = std::process::Command::new("true").spawn().unwrap();
    let pid = child.id();
    child.wait().unwrap();
    let lock = fixture
        .runtime
        .base()
        .paths()
        .state_dir
        .join(".crashed-op.lock");
    let holder = json!({"pid": pid, "acquired_at": "2026-10-03T00:00:00Z", "label": "crashed op"});
    fs::create_dir_all(lock.parent().unwrap()).unwrap();
    fs::write(&lock, holder.to_string()).unwrap();
    lock
}
