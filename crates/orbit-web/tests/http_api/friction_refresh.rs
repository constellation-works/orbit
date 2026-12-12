//! One Frictions refresh (Open list, Triaged list, Stats) computes the
//! workspace friction rates once and serves every response the same rates.

use serde_json::{Value, json};
use std::time::Duration;

use super::support::{Fixture, Server, isolated, json_ok};

const WORKSPACE: &str = "workspace=ws_http_fixture";

/// Workspace-wide friction rate computations the server has run so far.
fn computations(server: &Server) -> usize {
    server
        .task_query_trace()
        .iter()
        .filter(|span| span["target"] == "orbit.core.friction_stats")
        .count()
}

/// One default active refresh: Open list, Triaged list and Stats, in the order
/// the dashboard issues them. Returns the three bodies.
fn refresh(server: &Server) -> [Value; 3] {
    let open = json_ok(server.get(&format!("/api/frictions?status=open&limit=100&{WORKSPACE}")));
    let triaged = json_ok(server.get(&format!(
        "/api/frictions?status=triaged&limit=100&{WORKSPACE}"
    )));
    let stats = json_ok(server.get(&format!("/api/frictions/stats?{WORKSPACE}")));
    [open, triaged, stats]
}

#[test]
fn one_frictions_refresh_computes_the_rates_once() {
    isolated(
        "friction_refresh::one_frictions_refresh_computes_the_rates_once",
        || {
            let fixture = Fixture::new();
            let server = fixture.counted_task_server();

            // An empty workspace answers with zero counts and one computation.
            let [open, triaged, stats] = refresh(&server);
            assert_eq!(computations(&server), 1);
            assert_eq!(stats["total"], 0);
            assert_eq!(open["items"], json!([]));
            assert_eq!(triaged["items"], json!([]));
            assert_eq!(open["stats"], stats);
            assert_eq!(triaged["stats"], stats);

            // A dashboard write is visible to the very next read.
            let mut ids = Vec::new();
            for body in ["first", "second", "third"] {
                let created = json_ok(server.send(
                    "POST",
                    &format!("/api/frictions?{WORKSPACE}"),
                    json!({"body": body, "tags": ["tooling"]}),
                ));
                ids.push(created["id"].as_str().expect("friction id").to_string());
            }
            json_ok(server.send(
                "PATCH",
                &format!("/api/frictions/{}?{WORKSPACE}", ids[0]),
                json!({"status": "triaged"}),
            ));
            let before = computations(&server);
            let [open, triaged, stats] = refresh(&server);
            assert_eq!(computations(&server) - before, 1);
            assert_eq!(open["items"].as_array().expect("open items").len(), 2);
            assert_eq!(triaged["items"].as_array().expect("triaged items").len(), 1);
            assert_eq!(stats["total"], 3);
            assert_eq!(stats["open"], 2);
            assert_eq!(stats["triaged"], 1);
            assert_eq!(open["stats"], stats);
            assert_eq!(triaged["stats"], stats);
            assert!(
                open["tags"]
                    .as_array()
                    .expect("tags")
                    .contains(&json!("tooling"))
            );

            // The next ordinary refresh, once the memo has aged out, recomputes.
            std::thread::sleep(Duration::from_secs(3));
            let before = computations(&server);
            let [_, _, again] = refresh(&server);
            assert_eq!(computations(&server) - before, 1);
            assert_eq!(again, stats);

            json_ok(server.send(
                "POST",
                &format!("/api/frictions/{}/resolve?{WORKSPACE}", ids[1]),
                json!({}),
            ));
            let [_, _, resolved] = refresh(&server);
            assert_eq!(resolved["resolved"], 1);
            assert_eq!(resolved["open"], 1);
        },
    );
}

#[test]
fn unchanged_thirty_second_poll_reuses_task_metadata_and_changes_refresh_it() {
    isolated(
        "friction_refresh::unchanged_thirty_second_poll_reuses_task_metadata_and_changes_refresh_it",
        || {
            use orbit_core::app::task::{self, TaskAddParams, TaskUpdateParams};
            use orbit_types::task::TaskStatus;

            let fixture = Fixture::new();
            let task = task::add_task(
                fixture.runtime.run(),
                TaskAddParams {
                    title: "Attribution fixture".into(),
                    description: "Count the completed task".into(),
                    status: Some(TaskStatus::Backlog),
                    ..Default::default()
                },
            )
            .unwrap();
            let server = fixture.counted_task_server();
            let loads = || {
                server
                    .task_query_trace()
                    .iter()
                    .filter(|span| span["target"] == "orbit.core.friction_task_metadata")
                    .count()
            };
            let first = json_ok(server.get(&format!("/api/frictions?status=open&{WORKSPACE}")));
            assert_eq!(loads(), 1);
            std::thread::sleep(Duration::from_secs(3));
            let second = json_ok(server.get(&format!("/api/frictions?status=open&{WORKSPACE}")));
            assert_eq!(first, second);
            assert_eq!(
                loads(),
                1,
                "an unchanged poll must not load task metadata again"
            );

            orbit_core::adapter::tool_execution::run_tool(
                fixture.runtime.run(),
                "orbit.friction.add",
                json!({"body":"external change", "model":"grok"}),
            )
            .unwrap();
            task::force_update_task_with_identity(
                fixture.runtime.run(),
                &task.id,
                TaskUpdateParams {
                    status: Some(TaskStatus::Done),
                    implemented_by: Some(Some("grok".into())),
                    ..Default::default()
                },
                None,
                None,
            )
            .unwrap();
            std::thread::sleep(Duration::from_secs(3));
            let changed = json_ok(server.get(&format!("/api/frictions?status=open&{WORKSPACE}")));
            assert_eq!(changed["stats"]["total"], 1);
            assert_eq!(changed["stats"]["by_family"]["grok"]["tasks_done"], 1);
            assert_eq!(loads(), 2);
        },
    );
}

#[test]
fn frictions_list_avoids_repeat_import_and_taxonomy_work_and_matches_tool_json() {
    isolated(
        "friction_refresh::frictions_list_avoids_repeat_import_and_taxonomy_work_and_matches_tool_json",
        || {
            let fixture = Fixture::new();
            for index in 0..3 {
                orbit_core::adapter::tool_execution::run_tool(
                    fixture.runtime.run(),
                    "orbit.friction.add",
                    json!({
                        "title": format!("Open friction {index}"),
                        "body": format!("Open body {index}"),
                        "model": "claude",
                        "tags": ["tooling"],
                    }),
                )
                .unwrap();
            }
            for index in 0..2 {
                let added = orbit_core::adapter::tool_execution::run_tool(
                    fixture.runtime.run(),
                    "orbit.friction.add",
                    json!({
                        "title": format!("Triaged friction {index}"),
                        "body": format!("Triaged body {index}"),
                        "model": "codex",
                        "tags": ["automation"],
                    }),
                )
                .unwrap();
                orbit_core::adapter::tool_execution::run_tool(
                    fixture.runtime.run(),
                    "orbit.friction.update",
                    json!({
                        "id": added["id"].as_str().unwrap(),
                        "status": "triaged",
                    }),
                )
                .unwrap();
            }
            let resolved = orbit_core::adapter::tool_execution::run_tool(
                fixture.runtime.run(),
                "orbit.friction.add",
                json!({
                    "title": "Resolved friction",
                    "body": "Resolved body",
                    "model": "gemini",
                    "tags": ["tooling"],
                }),
            )
            .unwrap();
            orbit_core::adapter::tool_execution::run_tool(
                fixture.runtime.run(),
                "orbit.friction.resolve",
                json!({"id": resolved["id"].as_str().unwrap()}),
            )
            .unwrap();

            // Capture authoritative tool JSON for both statuses before serving.
            let expected_stats = orbit_core::adapter::tool_execution::run_tool(
                fixture.runtime.run(),
                "orbit.friction.stats",
                json!({}),
            )
            .unwrap();
            let expected_tags = orbit_core::adapter::tool_execution::run_tool(
                fixture.runtime.run(),
                "orbit.friction.tags",
                json!({}),
            )
            .unwrap();
            let expected_open_list = orbit_core::adapter::tool_execution::run_tool(
                fixture.runtime.run(),
                "orbit.friction.list",
                json!({
                    "status": "open",
                    "limit": 100,
                    "offset": 0,
                    "response_mode": "with_notes",
                }),
            )
            .unwrap();
            let expected_triaged_list = orbit_core::adapter::tool_execution::run_tool(
                fixture.runtime.run(),
                "orbit.friction.list",
                json!({
                    "status": "triaged",
                    "limit": 100,
                    "offset": 0,
                    "response_mode": "with_notes",
                }),
            )
            .unwrap();

            let server = fixture.counted_task_server();
            let count_target = |target: &str| {
                server
                    .task_query_trace()
                    .iter()
                    .filter(|span| span["target"] == target)
                    .count()
            };

            let open =
                json_ok(server.get(&format!("/api/frictions?limit=100&status=open&{WORKSPACE}")));
            assert_eq!(
                open,
                json!({
                    "stats": expected_stats,
                    "tags": expected_tags,
                    "items": expected_open_list["records"],
                }),
                "GET /api/frictions?status=open must match tool JSON exactly"
            );
            assert_eq!(
                count_target("orbit.store.friction_import_check"),
                1,
                "first request runs the one-time import-marker check once"
            );
            assert_eq!(
                count_target("orbit.store.friction_taxonomy_load"),
                1,
                "first request reads tags.yaml once"
            );
            let opens_after_first = count_target("orbit.core.friction_store_open");

            let triaged = json_ok(server.get(&format!(
                "/api/frictions?limit=100&status=triaged&{WORKSPACE}"
            )));
            assert_eq!(
                triaged,
                json!({
                    "stats": expected_stats,
                    "tags": expected_tags,
                    "items": expected_triaged_list["records"],
                }),
                "GET /api/frictions?status=triaged must match tool JSON exactly"
            );
            assert_eq!(
                count_target("orbit.core.friction_store_open") - opens_after_first,
                1,
                "a warm list request opens the friction store once (list + tags share one handle)"
            );
            assert_eq!(
                count_target("orbit.store.friction_import_check"),
                1,
                "subsequent list requests must not repeat the import-marker check"
            );
            assert_eq!(
                count_target("orbit.store.friction_taxonomy_load"),
                1,
                "unchanged tags.yaml must not be re-read on subsequent requests"
            );

            // Second open poll keeps all counts stable.
            let opens_before_third = count_target("orbit.core.friction_store_open");
            let open_again =
                json_ok(server.get(&format!("/api/frictions?limit=100&status=open&{WORKSPACE}")));
            assert_eq!(open_again, open);
            assert_eq!(
                count_target("orbit.core.friction_store_open") - opens_before_third,
                1
            );
            assert_eq!(count_target("orbit.store.friction_import_check"), 1);
            assert_eq!(count_target("orbit.store.friction_taxonomy_load"), 1);

            // Editing tags.yaml on disk must invalidate the stamped taxonomy cache immediately.
            let tags_path = orbit_core::runtime::data_root(fixture.runtime.base())
                .join("frictions")
                .join("tags.yaml");
            let mut raw_tags = std::fs::read_to_string(&tags_path).unwrap();
            raw_tags.push_str("perf-custom: \"Custom performance tag\"\n");
            std::fs::write(&tags_path, raw_tags).unwrap();

            let after_tag_edit =
                json_ok(server.get(&format!("/api/frictions?limit=100&status=open&{WORKSPACE}")));
            assert!(
                after_tag_edit["tags"]
                    .as_array()
                    .unwrap()
                    .contains(&json!("perf-custom")),
                "tags.yaml edit must appear on the next request: {}",
                after_tag_edit["tags"]
            );
            assert_eq!(
                count_target("orbit.store.friction_taxonomy_load"),
                2,
                "modified tags.yaml reloads once"
            );
            assert_eq!(
                count_target("orbit.store.friction_import_check"),
                1,
                "taxonomy reload must not trigger another import-marker check"
            );
        },
    );
}

#[cfg(unix)]
#[test]
fn friction_tool_calls_outside_repo_do_not_spawn_git_repeatedly() {
    isolated(
        "friction_refresh::friction_tool_calls_outside_repo_do_not_spawn_git_repeatedly",
        || {
            use std::os::unix::fs::PermissionsExt;

            let fixture = Fixture::new();
            let temp = tempfile::tempdir().expect("tempdir");
            // Keep both paths outside the fixture runtime's registered repo
            // root, so they reach the outside-repo checkout resolution. Cap Git
            // discovery at the scratch root: a worktree-local TMPDIR sits
            // inside an enclosing worktree that must not be discovered.
            let repo_root = fixture
                .work
                .parent()
                .expect("fixture repo root")
                .canonicalize()
                .expect("canonicalize fixture repo root");
            let scratch_root = temp
                .path()
                .canonicalize()
                .expect("canonicalize scratch root");
            let non_git = scratch_root.join("outside-home");
            std::fs::create_dir_all(&non_git).expect("non-git dir");
            let other_repo = scratch_root.join("other-repo");
            std::fs::create_dir_all(&other_repo).expect("other repo dir");
            assert!(
                std::process::Command::new("git")
                    .args(["init", "--quiet"])
                    .current_dir(&other_repo)
                    .status()
                    .expect("git init")
                    .success()
            );

            let real_git = std::env::var_os("PATH")
                .and_then(|paths| {
                    std::env::split_paths(&paths).find_map(|dir| {
                        let candidate = dir.join("git");
                        candidate.is_file().then_some(candidate)
                    })
                })
                .expect("real git on PATH");
            let git_ceiling_env = scratch_root.to_str().expect("UTF-8 git ceiling");
            let probe_git_discovery = |cwd: &std::path::Path| {
                std::process::Command::new(&real_git)
                    .args(["rev-parse", "--show-toplevel"])
                    .current_dir(cwd)
                    .env("GIT_CEILING_DIRECTORIES", git_ceiling_env)
                    .output()
                    .expect("probe git discovery")
            };
            for path in [&non_git, &other_repo] {
                assert!(
                    !path
                        .canonicalize()
                        .expect("canonicalize fixture path")
                        .starts_with(&repo_root),
                    "{} must be outside the registered repo root {}",
                    path.display(),
                    repo_root.display()
                );
            }
            let outside_git_probe = probe_git_discovery(&non_git);
            assert!(
                !outside_git_probe.status.success(),
                "non-git fixture must stay outside Git discovery: {}",
                String::from_utf8_lossy(&outside_git_probe.stderr)
            );
            let other_repo_probe = probe_git_discovery(&other_repo);
            assert!(
                other_repo_probe.status.success(),
                "fixture repo must remain discoverable below the Git ceiling: {}",
                String::from_utf8_lossy(&other_repo_probe.stderr)
            );
            assert_eq!(
                String::from_utf8_lossy(&other_repo_probe.stdout).trim(),
                other_repo
                    .canonicalize()
                    .expect("canonicalize fixture repo")
                    .display()
                    .to_string(),
                "Git must discover the fixture repo itself"
            );

            let shim_dir = temp.path().join("git-shim");
            std::fs::create_dir_all(&shim_dir).expect("shim dir");
            let count_file = temp.path().join("git-spawns");
            std::fs::write(&count_file, "").expect("count file");
            let shim_path = shim_dir.join("git");
            std::fs::write(
                &shim_path,
                format!(
                    "#!/bin/sh\nprintf 'x\\n' >> '{}'\nexec '{}' \"$@\"\n",
                    count_file.display(),
                    real_git.display()
                ),
            )
            .expect("write git shim");
            std::fs::set_permissions(&shim_path, std::fs::Permissions::from_mode(0o755))
                .expect("chmod git shim");

            let mut paths = vec![shim_dir];
            paths.extend(std::env::split_paths(
                &std::env::var_os("PATH").unwrap_or_default(),
            ));
            let joined_path = std::env::join_paths(paths).expect("join PATH");
            let mut vars: Vec<(std::ffi::OsString, std::ffi::OsString)> = fixture
                .runtime
                .env()
                .vars()
                .filter(|(key, _)| {
                    *key != std::ffi::OsStr::new("PATH")
                        && *key != std::ffi::OsStr::new("GIT_CEILING_DIRECTORIES")
                })
                .map(|(key, value)| (key.to_os_string(), value.to_os_string()))
                .collect();
            vars.push((std::ffi::OsString::from("PATH"), joined_path));
            vars.push((
                std::ffi::OsString::from("GIT_CEILING_DIRECTORIES"),
                std::ffi::OsString::from(git_ceiling_env),
            ));
            let runtime = orbit_core::runtime::from_kernel(
                (*fixture.runtime)
                    .clone()
                    .with_test_env(orbit_common::Env::from_vars(vars)),
            );
            let _git_ceiling_guard = orbit_common::test_env::scoped([(
                "GIT_CEILING_DIRECTORIES",
                Some(git_ceiling_env),
            )]);
            let spawn_count = || {
                std::fs::read_to_string(&count_file)
                    .map(|text| text.lines().count())
                    .unwrap_or(0)
            };

            let original_cwd = std::env::current_dir().expect("cwd");
            std::env::set_current_dir(&non_git).expect("chdir non-git");
            for _ in 0..3 {
                orbit_core::adapter::tool_execution::run_tool(
                    runtime.run(),
                    "orbit.friction.list",
                    json!({"status": "open", "limit": 10}),
                )
                .expect("list from non-git cwd");
            }
            assert_eq!(
                spawn_count(),
                0,
                "non-git cwd must not spawn git during friction tool calls"
            );

            std::env::set_current_dir(&other_repo).expect("chdir other repo");
            orbit_core::adapter::tool_execution::run_tool(
                runtime.run(),
                "orbit.friction.list",
                json!({"status": "open", "limit": 10}),
            )
            .expect("first list from other repo");
            std::fs::write(&count_file, "").expect("reset count");
            for _ in 0..3 {
                orbit_core::adapter::tool_execution::run_tool(
                    runtime.run(),
                    "orbit.friction.list",
                    json!({"status": "open", "limit": 10}),
                )
                .expect("repeat list from other repo");
            }
            std::env::set_current_dir(&original_cwd).expect("restore cwd");
            assert_eq!(
                spawn_count(),
                0,
                "unrelated git repo cwd must cache non-ownership and avoid repeat git spawns"
            );
        },
    );
}
