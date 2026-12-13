use orbit_core::app::task;
use orbit_core::app::task::TaskAddParams;
use orbit_core::runtime::OrbitRuntime;
use orbit_core::test_support::fixture_store;
use orbit_types::task::TaskStatus;
use orbit_types::task::{Task, TaskType};
use orbit_types::workspace::WorkspaceCheckout;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::fs;

use super::support::{Fixture, Server, isolated, json_ok, sent};

const FILTER: &str = "status=backlog,proposed&tags=page,release&type=bug&q=needle&limit=3";

const WORKSPACE: &str = "ws_http_fixture";

const OTHER: &str = "ws_http_pagination";

/// The dashboard Tasks board's default grouped read.
const BOARD: &str = "group=status&status=in-progress,review,blocked,proposed,backlog&limit=2&status_limit=backlog:3";

fn add_workspace(fixture: &Fixture) -> OrbitRuntime {
    let path = orbit_registry::workspace_registry::registry_path_for(&fixture.global);
    let mut registry = orbit_registry::workspace_registry::load_registry_from(&path).unwrap();
    let mut workspace = registry.workspaces[0].clone();
    workspace.id = OTHER.into();
    workspace.name = "pagination".into();
    let repo = fixture.path("pagination");
    let work = repo.join(".orbit");
    fs::create_dir_all(&work).unwrap();
    fs::write(
        work.join("config.yaml"),
        format!("schema_version: 1\nworkspace_id: {OTHER}\n"),
    )
    .unwrap();
    let checkout = WorkspaceCheckout::owner(OTHER.into(), repo, work);
    registry.workspaces.push(workspace.clone());
    registry.checkouts.push(checkout.clone());
    orbit_registry::workspace_registry::save_registry_to(&registry, &path).unwrap();
    orbit_cmd::test_support::open_registered_checkout(&fixture.global, &workspace, &checkout)
        .map(orbit_core::composition::Opening::into_runtime)
        .unwrap()
}

fn matching_task() -> TaskAddParams {
    TaskAddParams {
        title: "Needle pagination match".into(),
        description: "HTTP pagination fixture".into(),
        tags: vec!["page".into(), "release".into()],
        task_type: Some(TaskType::Bug),
        status: Some(TaskStatus::Backlog),
        ..Default::default()
    }
}

fn seed(fixture: &Fixture, other: &OrbitRuntime) -> Vec<(String, Task)> {
    let mut matches = Vec::new();
    // Interleave creation across workspaces so the aggregate must regroup
    // rows by workspace, and a page boundary falls inside a workspace.
    for index in 0..7 {
        for (workspace, runtime) in [(WORKSPACE, &fixture.runtime), (OTHER, other)] {
            let mut params = matching_task();
            if index % 2 == 0 {
                params.status = Some(TaskStatus::Proposed);
                params.title = format!("Pagination NEEDLE match {index}");
            }
            matches.push((
                workspace.into(),
                task::add_task(runtime.run(), params).unwrap(),
            ));
        }
    }
    // Newer rows matching all but one predicate must not consume the page limit.
    for runtime in [&fixture.runtime, other] {
        for mismatch in 0..5 {
            let mut params = matching_task();
            match mismatch {
                0 => params.status = Some(TaskStatus::Done),
                1 => params.tags = vec!["page".into()],
                2 => params.tags = vec!["release".into()],
                3 => params.task_type = Some(TaskType::Chore),
                _ => params.title = "Unrelated search text".into(),
            }
            task::add_task(runtime.run(), params).unwrap();
        }
    }
    matches.sort_by(|(_, a), (_, b)| {
        b.created_at
            .cmp(&a.created_at)
            .then_with(|| a.id.cmp(&b.id))
    });
    matches
}

fn page(server: &Server, endpoint: &str, filter: &str, cursor: Option<&str>) -> Value {
    let mut request = server.request("GET", &format!("{endpoint}?{filter}"));
    if let Some(cursor) = cursor {
        request = request.query(&[("cursor", cursor)]);
    }
    json_ok(sent("GET", endpoint, request))
}

fn ids(page: &Value) -> Vec<String> {
    page["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["id"].as_str().unwrap().to_string())
        .collect()
}

// Compare all full projections across polls, not only against the first poll:
// the first itself may have missed its deadline. Summary fields that are
// available on both sides still have to agree, including ordered identity.
pub(super) fn task_pages_match(left: &serde_json::Value, right: &serde_json::Value) -> bool {
    let (Some(left_rows), Some(right_rows)) = (left["items"].as_array(), right["items"].as_array())
    else {
        return false;
    };
    let mut left_page = left.clone();
    let mut right_page = right.clone();
    left_page["items"] = serde_json::Value::Null;
    right_page["items"] = serde_json::Value::Null;
    left_page == right_page
        && left_rows.len() == right_rows.len()
        && left_rows.iter().zip(right_rows).all(|(a, b)| {
            let degraded = |row: &serde_json::Value| row["degraded"] == true;
            if !degraded(a) && !degraded(b) {
                return a == b;
            }
            for row in [a, b].into_iter().filter(|row| degraded(row)) {
                if row["projection"] != "summary" {
                    return false;
                }
            }
            [
                "id",
                "status",
                "workspace_id",
                "workspace_name",
                "workspace_root",
            ]
            .into_iter()
            .all(|key| a.get(key).is_some() && a.get(key) == b.get(key))
                && a["created_at"]
                    .as_str()
                    .and_then(|value| chrono::DateTime::parse_from_rfc3339(value).ok())
                    .zip(
                        b["created_at"]
                            .as_str()
                            .and_then(|value| chrono::DateTime::parse_from_rfc3339(value).ok()),
                    )
                    .is_some_and(|(a, b)| a == b)
                && (a.get("title").is_none()
                    || b.get("title").is_none()
                    || a["title"] == b["title"])
        })
}

#[test]
fn pagination_page_comparison_rejects_real_changes() {
    let page = json!({"total": 2, "items": [
        {"id":"a", "status":"backlog", "workspace_id":"ws", "workspace_name":"ws",
         "workspace_root":"/ws", "created_at":"2026-01-01T00:00:00Z",
         "title":"first", "payload":1},
        {"id":"b", "status":"backlog", "workspace_id":"ws", "workspace_name":"ws",
         "workspace_root":"/ws", "created_at":"2026-01-01T00:00:00Z",
         "title":"second", "payload":2}
    ]});
    let mut changed = page.clone();
    changed["items"].as_array_mut().unwrap().swap(0, 1);
    assert!(!task_pages_match(&page, &changed));
    changed = page.clone();
    changed["items"][0]["id"] = json!("other");
    assert!(!task_pages_match(&page, &changed));
    changed = page.clone();
    changed["total"] = json!(3);
    assert!(!task_pages_match(&page, &changed));
    changed = page.clone();
    changed["items"][0]["payload"] = json!(42);
    assert!(!task_pages_match(&page, &changed));
}

#[test]
fn filtered_pages_reach_every_match_and_continue_stably_on_both_endpoints() {
    isolated(
        "pagination::filtered_pages_reach_every_match_and_continue_stably_on_both_endpoints",
        || {
            for aggregate in [false, true] {
                let fixture = Fixture::new();
                let other = add_workspace(&fixture);
                let matches = seed(&fixture, &other);
                let endpoint = if aggregate {
                    "/api/tasks/all"
                } else {
                    "/api/tasks"
                };
                let filter = format!("{FILTER}&workspace={WORKSPACE}");
                let expire_projection = fixture.path("expire-projection");
                let server = fixture.server_with_envs(
                    true,
                    &[(
                        "ORBIT_HTTP_TEST_EXPIRE_PROJECTION",
                        expire_projection.as_os_str(),
                    )],
                );
                // The aggregate reads workspace by workspace, in the order the
                // workspace picker lists them, so a status section never shows
                // one workspace's rows on both sides of another's across pages.
                let picker_order: Vec<String> = json_ok(server.get("/api/workspaces"))
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|workspace| workspace["id"].as_str().unwrap().to_string())
                    .collect();
                let mut expected: Vec<_> = matches
                    .iter()
                    .filter(|(workspace, _)| aggregate || workspace == WORKSPACE)
                    .collect();
                expected.sort_by_key(|(workspace, _)| {
                    picker_order.iter().position(|id| id == workspace).unwrap()
                });
                let expected: Vec<_> = expected
                    .into_iter()
                    .map(|(_, task)| task.id.clone())
                    .collect();
                let mut current = page(&server, endpoint, &filter, None);
                assert_eq!(current["total"], expected.len());
                if aggregate {
                    let replay = page(&server, endpoint, &filter, None);
                    assert!(
                        task_pages_match(&current, &replay),
                        "aggregate replay differs: {current:#} vs {replay:#}"
                    );
                    fs::write(&expire_projection, "expire").unwrap();
                    let replay = page(&server, endpoint, &filter, None);
                    fs::remove_file(&expire_projection).unwrap();
                    assert!(
                        replay["items"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .all(|row| row["degraded"] == true)
                    );
                    assert!(
                        task_pages_match(&current, &replay),
                        "aggregate replay differs: {current:#} vs {replay:#}"
                    );
                } else {
                    assert_eq!(current, page(&server, endpoint, &filter, None));
                }

                // A newer matching insert must not shift a keyset continuation.
                let inserted = json_ok(server.send(
                    "POST",
                    &format!("/api/tasks?workspace={WORKSPACE}"),
                    json!({"title":"Needle newer match", "description":"HTTP insert",
                        "tags":["page","release"], "task_type":"bug", "status":"backlog",
                        "complexity":"low"}),
                ));
                let inserted_id = inserted["id"].as_str().unwrap();
                let mut seen = Vec::new();
                let mut pages = 0;
                loop {
                    let rows = current["items"].as_array().unwrap();
                    assert_eq!(current["offset"], seen.len());
                    assert_eq!(current["limit"], 3);
                    assert_eq!(rows.len(), 3.min(expected.len() - seen.len()));
                    assert_eq!(current["total"], expected.len() + usize::from(pages > 0));
                    if aggregate {
                        for row in rows {
                            let owner = &matches
                                .iter()
                                .find(|(_, task)| task.id == row["id"])
                                .unwrap()
                                .0;
                            assert_eq!(row["workspace_id"], *owner);
                        }
                    }
                    seen.extend(ids(&current));
                    pages += 1;
                    assert!(pages <= expected.len(), "continuation must terminate");
                    let Some(cursor) = current["next_cursor"].as_str() else {
                        break;
                    };
                    let next = page(&server, endpoint, &filter, Some(cursor));
                    let replay = page(&server, endpoint, &filter, Some(cursor));
                    assert!(
                        if aggregate {
                            task_pages_match(&next, &replay)
                        } else {
                            next == replay
                        },
                        "replaying a continuation is stable: {next:#} vs {replay:#}"
                    );
                    current = next;
                }
                assert!(pages > 1);
                assert_eq!(
                    seen, expected,
                    "all filtered matches in order, with no omissions"
                );
                assert_eq!(
                    seen.iter().collect::<BTreeSet<_>>().len(),
                    seen.len(),
                    "no duplicates"
                );
                let restarted = page(&server, endpoint, &filter, None);
                assert_eq!(restarted["total"], expected.len() + 1);
                assert_eq!(
                    ids(&restarted)[0],
                    inserted_id,
                    "a fresh traversal sees the insert"
                );
            }
        },
    );
}

fn refused(server: &Server, endpoint: &str, filter: &str, cursor: &str) {
    let response = server
        .request("GET", &format!("{endpoint}?{filter}"))
        .query(&[("cursor", cursor)])
        .send()
        .unwrap();
    let status = response.status().as_u16();
    let body: Value = response.json().unwrap();
    assert_eq!(status, 400, "cursor refusal on {endpoint}: {body}");
    assert!(body["error"].is_string(), "structured refusal: {body}");
}

fn snapshot(runtime: &OrbitRuntime) -> Value {
    json!(
        task::list_tasks(runtime.stored())
            .unwrap()
            .iter()
            .map(|task| json!({
                "task": task,
                "comments": task::get_task_comments(runtime.stored(), &task.id).unwrap(),
                "history": task::get_task_history(runtime.stored(), &task.id).unwrap(),
                "artifacts": task::get_task_artifacts(runtime.stored(), &task.id).unwrap(),
            }))
            .collect::<Vec<_>>()
    )
}

#[test]
fn invalid_filter_workspace_and_endpoint_cursors_are_refused_without_state_changes() {
    isolated(
        "pagination::invalid_filter_workspace_and_endpoint_cursors_are_refused_without_state_changes",
        || {
            let fixture = Fixture::new();
            let other = add_workspace(&fixture);
            seed(&fixture, &other);
            let server = fixture.server(false);
            let filter = format!("{FILTER}&workspace={WORKSPACE}");
            let before = [snapshot(&fixture.runtime), snapshot(&other)];
            let endpoints = ["/api/tasks", "/api/tasks/all"];
            let first = endpoints.map(|endpoint| page(&server, endpoint, &filter, None));
            for (index, endpoint) in endpoints.iter().enumerate() {
                let cursor = first[index]["next_cursor"].as_str().unwrap();
                for malformed in ["not!a-cursor".to_string(), "e30".into(), "x".repeat(4097)] {
                    refused(&server, endpoint, &filter, &malformed);
                }
                for changed in [
                    FILTER.replace("backlog,proposed", "backlog"),
                    FILTER.replace("page,release", "page"),
                    FILTER.replace("type=bug", "type=chore"),
                    FILTER.replace("q=needle", "q=other"),
                    FILTER.replace("limit=3", "limit=2"),
                ] {
                    refused(
                        &server,
                        endpoint,
                        &format!("{changed}&workspace={WORKSPACE}"),
                        cursor,
                    );
                }
                refused(&server, endpoints[1 - index], &filter, cursor);
                if *endpoint == "/api/tasks" {
                    refused(
                        &server,
                        endpoint,
                        &format!("{FILTER}&workspace={OTHER}"),
                        cursor,
                    );
                }
                let replay = page(&server, endpoint, &filter, None);
                assert!(if *endpoint == "/api/tasks/all" {
                    task_pages_match(&replay, &first[index])
                } else {
                    replay == first[index]
                });
                let continuation = page(&server, endpoint, &filter, Some(cursor));
                assert_eq!(
                    continuation["offset"], 3,
                    "refusals preserve the valid continuation"
                );
                assert_eq!(continuation["items"].as_array().unwrap().len(), 3);
                assert_eq!(
                    [snapshot(&fixture.runtime), snapshot(&other)],
                    before,
                    "refused cursors preserve tasks, history, comments, and artifacts in both workspaces"
                );
            }
            // Aggregate scope is the active workspace set, not the workspace query parameter.
            let single = Fixture::new();
            let single_server = single.server(false);
            refused(
                &single_server,
                "/api/tasks/all",
                &filter,
                first[1]["next_cursor"].as_str().unwrap(),
            );
            assert!(
                task::list_tasks(single.runtime.stored())
                    .unwrap()
                    .is_empty()
            );
        },
    );
}

fn freshness_scans(server: &Server, read: impl FnOnce() -> Value) -> (Value, usize) {
    let before = server.task_query_trace().len();
    let body = read();
    let scans = server.task_query_trace()[before..]
        .iter()
        .filter(|row| row["span"]["name"] == "task_index_freshness")
        .count();
    (body, scans)
}

fn section<'a>(grouped: &'a Value, status: &str) -> &'a Value {
    grouped["sections"]
        .as_array()
        .unwrap()
        .iter()
        .find(|section| section["status"] == status)
        .unwrap_or_else(|| panic!("no {status} section: {grouped}"))
}

/// A settled grouped request validates the workspace task index once for all
/// its sections, and each section answers exactly what the ungrouped listing
/// of that status answers. A later request still sees status moves and an
/// out-of-band envelope edit, which the stale row's own envelope serves.
#[test]
fn grouped_task_sections_share_one_index_freshness_validation() {
    isolated(
        "pagination::grouped_task_sections_share_one_index_freshness_validation",
        || {
            let fixture = Fixture::new();
            let runtime = &fixture.runtime;
            let add = |title: &str, status| {
                let mut params = matching_task();
                params.title = title.into();
                params.status = Some(status);
                task::add_task(runtime.run(), params).unwrap()
            };
            let mut backlog = Vec::new();
            for index in 0..5 {
                backlog.push(add(&format!("Needle backlog {index}"), TaskStatus::Backlog));
            }
            let mover = add("Needle mover", TaskStatus::Proposed);
            add("Needle proposed", TaskStatus::Proposed);
            add("Needle active", TaskStatus::InProgress);
            add("Needle review", TaskStatus::Review);
            add("Elsewhere", TaskStatus::Backlog);
            let detail = &backlog[4].id;
            let server = fixture.counted_task_server();
            for filter in ["status=none,backlog", "status=none&status=backlog"] {
                let page = json_ok(server.get(&format!("/api/tasks?{filter}")));
                assert_eq!(page["total"], 6, "{filter}: {page}");
            }
            let board = format!("{BOARD}&q=needle&tags=page&detail={detail}");
            let read = || {
                json_ok(sent(
                    "GET",
                    "/api/tasks",
                    server.request("GET", &format!("/api/tasks?{board}")),
                ))
            };
            // Settle the index (and any envelope proofs) before counting.
            read();
            let (grouped, scans) = freshness_scans(&server, read);
            assert_eq!(
                scans, 1,
                "one whole-workspace freshness validation serves every section"
            );
            let order: Vec<_> = grouped["sections"]
                .as_array()
                .unwrap()
                .iter()
                .map(|section| section["status"].as_str().unwrap())
                .collect();
            assert_eq!(
                order,
                ["in-progress", "review", "blocked", "proposed", "backlog"]
            );
            assert_eq!(grouped["total"], 9, "{grouped}");
            assert_eq!(grouped["detail"]["id"], json!(detail), "{grouped}");
            for (status, limit, total) in [
                ("in-progress", 2, 1),
                ("review", 2, 1),
                ("blocked", 2, 0),
                ("proposed", 2, 2),
                ("backlog", 3, 5),
            ] {
                let section = section(&grouped, status);
                let flat = page(
                    &server,
                    "/api/tasks",
                    &format!("status={status}&q=needle&tags=page&limit={limit}"),
                    None,
                );
                assert_eq!(section["total"], total, "{status}: {section}");
                assert_eq!(section["limit"], limit, "{status}: {section}");
                for key in ["items", "total", "truncated", "offset"] {
                    assert_eq!(section[key], flat[key], "{status} {key} parity");
                }
                assert_eq!(
                    section["next_cursor"].is_string(),
                    total > limit,
                    "{status}: {section}"
                );
            }
            // A section's cursor still continues that status alone.
            let rest = page(
                &server,
                "/api/tasks",
                "group=status&status=backlog&q=needle&tags=page&limit=3",
                section(&grouped, "backlog")["next_cursor"].as_str(),
            );
            let mut reached = ids(section(&grouped, "backlog"));
            reached.extend(ids(&rest["sections"][0]));
            let mut expected: Vec<_> = backlog.iter().map(|task| task.id.clone()).collect();
            expected.reverse();
            assert_eq!(reached, expected);
            // Errors are unchanged: a cursor still binds one section.
            let refused = sent(
                "GET",
                "/api/tasks",
                server.request(
                    "GET",
                    "/api/tasks?group=status&status=backlog,proposed&cursor=x",
                ),
            );
            assert_eq!(refused.status(), 400);

            // A status move between requests shows on the next request.
            task::update_task_as_human(
                runtime.run(),
                &mover.id,
                orbit_core::app::task::TaskUpdateParams {
                    status: Some(TaskStatus::Backlog),
                    ..Default::default()
                },
                "test operator".into(),
            )
            .unwrap();
            let moved = read();
            assert_eq!(section(&moved, "proposed")["total"], 1, "{moved}");
            assert_eq!(section(&moved, "backlog")["total"], 6, "{moved}");
            assert_eq!(
                section(&moved, "backlog")["items"][0]["id"],
                json!(mover.id)
            );

            // An out-of-band envelope edit leaves the index stale. The board
            // is a display read: it reads the stale task from its envelope
            // inside the same single freshness validation, so the retagged
            // task no longer matches the tag filter, and it leaves the index
            // for a coordinated read to repair.
            let registry = fixture_store::maintenance::task_registry::TaskRegistryStore::open(
                &fixture_store::maintenance::task_registry::task_registry_path(&fixture.global),
            )
            .unwrap();
            let binding = registry.find_task_binding(&mover.id).unwrap().unwrap();
            let envelope_path = binding.canonical_path.join("task.yaml");
            let mut envelope: orbit_types::task::TaskEnvelopeV2 =
                serde_yaml::from_str(&fs::read_to_string(&envelope_path).unwrap()).unwrap();
            envelope.tags = vec!["release".into()];
            fs::write(&envelope_path, serde_yaml::to_string(&envelope).unwrap()).unwrap();
            let (edited, scans) = freshness_scans(&server, read);
            assert_eq!(
                scans, 1,
                "a stale row costs its own envelope, not another validation"
            );
            assert_eq!(section(&edited, "backlog")["total"], 5, "{edited}");
            assert!(
                !ids(section(&edited, "backlog")).contains(&mover.id),
                "{edited}"
            );
            let (again, scans) = freshness_scans(&server, read);
            assert_eq!(scans, 1, "{again}");
            assert_eq!(
                section(&again, "backlog")["total"],
                5,
                "an unrepaired index still answers from the envelope: {again}"
            );
        },
    );
}

/// A held bundle lock delays hydration but leaves the candidate envelope
/// unchanged. Keep the lock until the response arrives: a serial or joined
/// reader cannot finish until the HTTP client's failure deadline.
#[test]
fn slow_aggregate_row_keeps_its_place_and_other_rows_finish() {
    use orbit_core::test_support::fixture_store::maintenance::task_registry::{
        TaskRegistryStore, task_registry_path,
    };

    isolated(
        "pagination::slow_aggregate_row_keeps_its_place_and_other_rows_finish",
        || {
            let fixture = Fixture::new();
            let other = add_workspace(&fixture);
            let slow = task::add_task(
                fixture.runtime.run(),
                TaskAddParams {
                    status: Some(TaskStatus::Blocked),
                    ..matching_task()
                },
            )
            .unwrap();
            let other_section = task::add_task(fixture.runtime.run(), matching_task()).unwrap();
            let other_workspace = task::add_task(
                other.run(),
                TaskAddParams {
                    status: Some(TaskStatus::Blocked),
                    ..matching_task()
                },
            )
            .unwrap();
            let binding = TaskRegistryStore::open(&task_registry_path(&fixture.global))
                .unwrap()
                .find_task_binding(&slow.id)
                .unwrap()
                .unwrap();
            let server = fixture.server(false);
            let endpoint = "/api/tasks/all?group=status&status=blocked,backlog&limit=25";
            let held = orbit_common::fs::io::with_exclusive_file_lock(
                &binding.canonical_path.with_extension("bundle"),
                "slow aggregate task fixture",
                || {
                    server
                        .request("GET", endpoint)
                        .timeout(std::time::Duration::from_secs(3))
                        .send()
                        .and_then(reqwest::blocking::Response::error_for_status)
                        .and_then(|response| response.json::<Value>())
                        .map_err(std::io::Error::other)
                },
            )
            .expect("the board must answer while a candidate's bundle remains locked");
            let section = |status: &str| {
                held["sections"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|section| section["status"] == status)
                    .unwrap()
            };
            let row = |status: &str, id: &str| {
                section(status)["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|row| row["id"] == id)
                    .unwrap()
            };
            assert_eq!(section("blocked")["total"], 2);
            assert_eq!(row("blocked", &slow.id)["workspace_id"], WORKSPACE);
            assert_eq!(row("blocked", &slow.id)["degraded"], true);
            assert_eq!(
                row("blocked", &other_workspace.id)["title"],
                other_workspace.title
            );
            assert_eq!(
                row("backlog", &other_section.id)["title"],
                other_section.title
            );
            assert_eq!(held["unavailable"], json!([]));

            let settled = json_ok(server.get(endpoint));
            let recovered = settled["sections"]
                .as_array()
                .unwrap()
                .iter()
                .flat_map(|section| section["items"].as_array().unwrap())
                .find(|row| row["id"] == slow.id)
                .unwrap();
            assert_eq!(recovered["title"], slow.title);
            assert_eq!(recovered["degraded"], Value::Null);
        },
    );
}
