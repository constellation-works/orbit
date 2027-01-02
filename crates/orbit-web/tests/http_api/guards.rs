use orbit_types::workflow::JobRunState;
use serde_json::{Value, json};
use std::collections::BTreeSet;

use super::support::{Fixture, Server, isolated, refusal_body};

/// Ordinary writes intentionally outside the exceptional-operation registry.
/// New methods/paths default to operator-only, so a new unguarded route fails.
/// Resume and auto-drain are ordinary only when the request does not ask for completion.
const ORDINARY_WRITES: &[(&str, &str)] = &[
    ("POST", "/tasks"),
    ("PATCH", "/tasks/{id}"),
    ("POST", "/tasks/{id}/comments"),
    ("POST", "/tasks/{id}/approve"),
    ("POST", "/tasks/{id}/reject"),
    ("POST", "/tasks/{id}/archive"),
    ("POST", "/frictions"),
    ("PATCH", "/frictions/{id}"),
    ("POST", "/frictions/{id}/resolve"),
    ("POST", "/job-runs/{id}/resume"),
    ("POST", "/workflows/auto"),
    ("POST", "/workflows/ship"),
    ("POST", "/runs/{id}/cancel"),
    ("POST", "/metrics/invocations"),
    // A page call runs only a declared read-only tool of its page, the same
    // read a panel makes for any session.
    ("POST", "/plugins/{namespace}/pages/{page}/call"),
    // The ticket exchange grants no operator capability: it answers a press
    // token only for a ticket minted under this host's press key.
    ("POST", "/session"),
    // "Add a browser" mints a ticket behind the press gate, so only an
    // enrolled browser reaches it.
    ("POST", "/session/ticket"),
];

#[test]
fn task_mutations_redact_prose_before_persistence() {
    isolated(
        "guards::task_mutations_redact_prose_before_persistence",
        || {
            let fixture = Fixture::new();
            let server = fixture.server(true);
            let token = format!("ghp_{}", "b".repeat(36));
            let text = format!("diagnostic GITHUB_TOKEN={token}");
            let safe = "diagnostic GITHUB_TOKEN=[REDACTED_SECRET]";
            let task = super::support::json_ok(server.send(
                "POST",
                "/api/tasks?workspace=ws_http_fixture",
                json!({"title":"Redaction fixture", "description":"HTTP mutation test",
                "acceptance_criteria":["Persist scrubbed prose"], "complexity":"low"}),
            ));
            let id = task["id"].as_str().unwrap();
            let uri = format!("/api/tasks/{id}?workspace=ws_http_fixture");
            let updated = super::support::json_ok(server.send(
                "PATCH",
                &uri,
                json!({"title":text, "description":text, "plan":text, "execution_summary":text,
                "acceptance_criteria":[text,"ordinary criterion"], "comment":text}),
            ));
            for field in ["title", "description", "plan", "execution_summary"] {
                assert_eq!(updated[field], safe, "updated {field}");
            }
            assert_eq!(
                updated["acceptance_criteria"],
                json!([safe, "ordinary criterion"])
            );
            super::support::json_ok(server.send(
                "POST",
                &format!("/api/tasks/{id}/comments?workspace=ws_http_fixture"),
                json!({"message":text}),
            ));
            let approved = super::support::json_ok(server.send(
                "POST",
                &format!("/api/tasks/{id}/approve?workspace=ws_http_fixture"),
                json!({"note":text,"comment":text}),
            ));
            assert_eq!(approved["status"], "backlog");
            assert!(
                approved["history"].as_array().unwrap().iter().any(|event| {
                    event["event"] == "proposal_approved" && event["note"] == safe
                })
            );
            let rejected = super::support::json_ok(server.send(
                "POST",
                &format!("/api/tasks/{id}/reject?workspace=ws_http_fixture"),
                json!({"note":text,"comment":text}),
            ));
            assert_eq!(rejected["status"], "rejected");
            assert!(
                rejected["history"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|event| { event["event"] == "backlog_rejected" && event["note"] == safe })
            );
            let persisted = super::support::json_ok(server.get(&uri));
            let comments = persisted["comments"].as_array().unwrap();
            assert_eq!(comments.len(), 4);
            assert!(comments.iter().all(|comment| comment["message"] == safe));
            // The selected logical workspace may use a different persisted
            // task partition. Locate its canonical bundle by the created ID.
            let bundle = std::fs::read_dir(fixture.global.join("tasks/workspaces"))
                .unwrap()
                .map(|entry| entry.unwrap().path().join(id))
                .find(|path| path.is_dir())
                .expect("persisted task bundle");
            for name in [
                "task.yaml",
                "description.md",
                "plan.md",
                "execution-summary.md",
                "acceptance.md",
                "comments.jsonl",
                "events.jsonl",
            ] {
                let content = std::fs::read_to_string(bundle.join(name)).unwrap();
                assert!(!content.contains(&token), "task secret leaked into {name}");
                assert!(
                    content.contains("[REDACTED_SECRET]"),
                    "scrubbed prose missing from {name}"
                );
            }
        },
    );
}

/// Discover paths from registrations, then ask the real HTTP router for methods.
/// This source input is only discovery for a security guard, never a text assertion.
/// A nonliteral registration, or a `.merge`/`.nest`, which this cannot expand,
/// fails closed instead of silently dropping coverage.
pub(super) fn registered_paths() -> Vec<&'static str> {
    let routes = include_str!("../../src/api/route.rs");
    assert!(
        !routes.contains(".nest(") && !routes.contains(".nest_service("),
        "router-wide origin/operator safety coverage cannot expand a nested router"
    );
    assert!(
        !routes.contains(".merge("),
        "router-wide origin/operator safety coverage cannot expand a merged router"
    );
    literal_paths(routes)
}

fn literal_paths(source: &'static str) -> Vec<&'static str> {
    source
        .split(".route(")
        .skip(1)
        .map(|registration| {
            registration
                .trim_start()
                .strip_prefix('"')
                .and_then(|literal| literal.split('"').next())
                .expect(
                    "router-wide origin/operator safety coverage requires discoverable route paths",
                )
        })
        .collect()
}

pub(super) fn body(path: &str) -> Value {
    match path {
        "/tasks/{id}/close" => {
            json!({"expected_status":"backlog", "status":"archived"})
        }
        "/distributed/handoffs/{id}/retry" => {
            json!({"expected_candidate_commit":"a","expected_base_commit":"b","expected_latest_attempt":1,"expected_latest_state":"stopped","reason":"HTTP guard check","request_key":"guard-fixture"})
        }
        "/distributed/owner/{id}/approval" => {
            json!({"version":{},"request_id":"guard-fixture","withdraw":false})
        }
        "/runs/{id}/replay" => json!({}),
        "/decisions/{id}/answer" => json!({"answer":"dismiss"}),
        "/config/keys/{key}" => json!({"value":"agent-main","init":"fresh"}),
        "/config/crews/{name}" => json!({"fields":{}}),
        "/routines/clock" => json!({
            "action":"disable", "machine_name":"fixture", "expected_enabled":true,
            "expected_cadence_seconds":300,
        }),
        "/routines/toggle" => json!({
            "name":"missing", "source":"fixture", "target":"job:missing",
            "machine_name":"fixture", "expected_enabled":true,"enabled":false,
        }),
        "/routines/trigger" => json!({
            "name":"missing", "source":"fixture", "target":"job:missing",
            "machine_name":"fixture",
            "expected_trigger":{"cron":"0 * * * *","missed_run":"skip"},
            "trigger":{"cron":"0 * * * *","missed_run":"skip"},
        }),
        "/routines/breaker" => json!({
            "name":"missing", "source":"fixture", "action":"reset", "machine_name":"fixture",
        }),
        "/auto-tasks/create" => json!({
            "name":"guard-fixture",
            "schedule":{"every_minutes":60},
            "template":{"title":"Guard fixture"},
            "enabled":false,
        }),
        "/auto-tasks/toggle" => json!({"name":"missing","expected_enabled":true,"enabled":false}),
        "/auto-tasks/delete" => json!({"name":"missing"}),
        "/auto-tasks/schedule" => json!({
            "name":"missing",
            "expected_schedule":{"cron":"0 * * * *"},
            "schedule":{"cron":"0 * * * *"},
        }),
        "/auto-tasks/mint" => json!({"name":"missing","acknowledge_unconditional":true}),
        "/workflows/auto" => json!({"for_duration":"1m","complete":false}),
        "/plugins/{namespace}/pages/{page}/actions/confirm"
        | "/plugins/{namespace}/pages/{page}/actions/run"
        | "/plugins/{namespace}/pages/{page}/actions/cancel" => {
            json!({"tool":"mutate","input":{"value":1}})
        }
        _ => json!({
            "title":"guard fixture", "description":"HTTP guard check", "scope":"host",
            "expected_candidate_commit":"a", "expected_base_commit":"b",
            "expected_phase":"claimed", "request_id":"guard-fixture", "status":"blocked",
            "reason":"HTTP guard check", "comment":"HTTP guard check",
            "task_ids":["missing"], "mode":"local",
        }),
    }
}

/// The origin guard's answer.
fn cross_origin_refusal() -> Value {
    json!({
        "error": "cross-origin requests not allowed",
        "code": "cross_origin_refused",
    })
}

/// A registered path with `id` and stand-ins for its captures.
pub(super) fn concrete(path: &str, id: &str) -> String {
    path.replace("{id}", id)
        .replace("{key}", "workflow.base_branch")
        .replace("{name}", "missing")
        .replace("{namespace}", "missing")
        .replace("{panel}", "missing")
        .replace("{page}", "missing")
        .replace("{kind}", "routine")
        .replace("{batch}", "missing")
        .replace("{step}", "requeue")
        .replace("{check}", "review")
        .replace("{*path}", "missing")
        .replace("{*rest}", "tasks")
}

/// The unsafe methods the real router serves at `uri`, registered as `path`.
pub(super) fn write_methods(server: &Server, path: &str, uri: &str) -> Vec<String> {
    let discovery = server.request("OPTIONS", uri).send().unwrap();
    assert_eq!(discovery.status().as_u16(), 405, "route discovery: {path}");
    discovery
        .headers()
        .get("allow")
        .expect("router's HTTP Allow header")
        .to_str()
        .unwrap()
        .split(',')
        .map(str::trim)
        .filter(|method| matches!(*method, "POST" | "PUT" | "PATCH" | "DELETE"))
        .map(str::to_string)
        .collect()
}

#[test]
fn every_router_mutation_enforces_origin_and_operator_policy() {
    isolated(
        "guards::every_router_mutation_enforces_origin_and_operator_policy",
        || {
            let fixture = Fixture::new();
            fixture.job("resume_guard_fixture");
            // Resume inherits its source's saved input, not the HTTP body, so
            // each control that input carries needs its own authority.
            let resumes = [
                ("jrun-resume-review", json!({"completion":"review"}), None),
                (
                    "jrun-resume-done",
                    json!({"completion":"done"}),
                    Some("auto_drain.complete"),
                ),
                (
                    "jrun-resume-approve",
                    json!({"completion":"review","approve_proposed":true}),
                    Some("auto_drain.approve_proposed"),
                ),
                (
                    "jrun-resume-auto-fix",
                    json!({"completion":"review","auto_fix":true}),
                    Some("auto_drain.auto_fix"),
                ),
                (
                    "jrun-resume-mode",
                    json!({"auto_concurrency":"enforce","auto_concurrency_source":"explicit"}),
                    Some("auto_drain.auto_concurrency"),
                ),
            ];
            for (id, input, _) in &resumes {
                let mut source = fixture.seed_run(id, "resume_guard_fixture", JobRunState::Failed);
                source.input = Some(input.clone());
                fixture.save_run(&source);
            }
            // An answer is judged for its request's gate, so the request exists.
            let decision =
                super::decisions::blocked_task_with_request(&fixture.runtime, "Guarded answer").id;
            let decision = decision.as_str();
            let operator = fixture.server(true);
            let agent = fixture.server(false);
            let mut mutations = BTreeSet::new();
            for (path, id) in registered_paths().into_iter().flat_map(|path| {
                let ids: Vec<&str> = match path {
                    "/job-runs/{id}/resume" => resumes.iter().map(|(id, ..)| *id).collect(),
                    "/decisions/{id}/answer" => vec![decision],
                    _ => vec!["missing"],
                };
                ids.into_iter().map(move |id| (path, id))
            }) {
                let uri = format!("/api{}?workspace=ws_http_fixture", concrete(path, id));
                for method in write_methods(&operator, path, &uri) {
                    let method = method.as_str();
                    mutations.insert((method.to_string(), path.to_string()));
                    // Cover CSRF, DNS rebinding, missing/malformed host, and authority mismatch.
                    for (host, origin) in [
                        (None, None),
                        (None, Some("https://attacker.example")),
                        (Some("attacker.example"), Some(operator.origin.as_str())),
                        (Some(""), Some(operator.origin.as_str())),
                        (None, Some("http://localhost:1")),
                        (None, Some("null")),
                    ] {
                        let mut request = operator.request(method, &uri).json(&body(path));
                        if let Some(host) = host {
                            request = request.header("host", host);
                        }
                        if let Some(origin) = origin {
                            request = request.header("origin", origin);
                        }
                        let response = request.send().unwrap();
                        assert_eq!(
                            response.status().as_u16(),
                            403,
                            "origin guard must protect {method} {path}, host={host:?}, origin={origin:?}"
                        );
                        assert_eq!(response.headers()["x-content-type-options"], "nosniff");
                        let payload: Value = response.json().unwrap();
                        assert!(payload["error"].is_string(), "{payload}");
                    }

                    let bodies = if path == "/workflows/auto" {
                        vec![
                            json!({"for_duration":"1m","complete":false}),
                            json!({"for_duration":"1m","complete":true}),
                            json!({"for_duration":"1m","approve_proposed":true}),
                            json!({"for_duration":"1m","auto_fix":true}),
                        ]
                    } else {
                        vec![body(path)]
                    };
                    for probe_body in bodies {
                        // With or without `--operator`, a client that holds no
                        // press token writes nothing. The exchange is how it
                        // gets one.
                        for server in [&operator, &agent] {
                            if path == "/session" {
                                continue;
                            }
                            let response = server
                                .unenrolled_request(method, &uri)
                                .header("origin", &server.origin)
                                .json(&probe_body)
                                .send()
                                .unwrap();
                            assert_eq!(response.status().as_u16(), 403, "{method} {path}");
                            let refusal: Value = response.json().unwrap();
                            assert_eq!(
                                refusal["code"], "press_token_required",
                                "{method} {path}: {refusal}"
                            );
                        }
                        let response = agent.send(method, &uri, probe_body.clone());
                        let status = response.status().as_u16();
                        let payload: Value = response.json().unwrap();
                        let resume_control = resumes
                            .iter()
                            .find(|(resume, ..)| *resume == id)
                            .and_then(|(.., operation)| *operation);
                        let completion_auto =
                            path == "/workflows/auto" && probe_body["complete"] == true;
                        let approve_auto =
                            path == "/workflows/auto" && probe_body["approve_proposed"] == true;
                        let repair_auto =
                            path == "/workflows/auto" && probe_body["auto_fix"] == true;
                        let operator_only = resume_control.is_some()
                            || completion_auto
                            || approve_auto
                            || repair_auto;
                        if ORDINARY_WRITES.contains(&(method, path)) && !operator_only {
                            assert_ne!(
                                payload["code"], "authorization_denied",
                                "ordinary write must preserve agent admission: {method} {path}: {status} {payload}"
                            );
                        } else {
                            assert_eq!(
                                status, 403,
                                "operator guard must protect {method} {path}: {payload}"
                            );
                            assert_eq!(
                                payload["code"], "authorization_denied",
                                "{method} {path}: {payload}"
                            );
                            if let Some(operation) = resume_control {
                                assert_eq!(payload["operation"], operation);
                            }
                            if completion_auto {
                                assert_eq!(payload["operation"], "auto_drain.complete");
                            }
                            if repair_auto {
                                assert_eq!(payload["operation"], "auto_drain.auto_fix");
                            }
                            if approve_auto {
                                assert_eq!(payload["operation"], "auto_drain.approve_proposed");
                            }
                        }
                    }
                }
            }
            for &(method, path) in ORDINARY_WRITES {
                assert!(
                    mutations.contains(&(method.into(), path.into())),
                    "stale authorization exception has no HTTP route: {method} {path}"
                );
            }
            assert!(
                !mutations.is_empty(),
                "router-wide mutation security table must execute HTTP checks"
            );
        },
    );
}

#[test]
fn effective_config_lists_every_crew_setting_and_enabled_auto_task() {
    isolated(
        "guards::effective_config_lists_every_crew_setting_and_enabled_auto_task",
        || {
            let fixture = Fixture::new();
            let global_path = fixture.global.join("config.toml");
            let mut global = std::fs::read_to_string(&global_path).unwrap();
            global.push_str(concat!(
                "\n[workflow]\ndefault_crew = \"opus\"\n",
                "low_complexity_crews = [\"haiku\", \" haiku \"]\n",
                "medium_complexity_crews = [\" sol : 2 \"]\n",
                "hard_complexity_crews = [\"opus\"]\n",
                "xhard_complexity_crews = [\"opus:3\"]\n",
                "\n[workflow.purpose_crews]\nreview = \"opus\"\n",
                "final_recovery = [\"opus:20\", \"sol:100\"]\n",
                "\n[crews.opus]\nprovider = \"claude\"\nmodel = \"opus\"\n",
                "\n[crews.sol]\nprovider = \"codex\"\nmodel = \"fixture-sol\"\n",
                "\n[crews.haiku]\nprovider = \"claude\"\nmodel = \"haiku\"\n",
                "\n[crews.grok]\nprovider = \"grok\"\nmodel = \"fixture-grok\"\n",
            ));
            std::fs::write(global_path, global).unwrap();
            std::fs::write(
                fixture.work.join("config.toml"),
                "[workflow.purpose_crews]\nreview = \"haiku\"\n",
            )
            .unwrap();
            let definitions = fixture.work.join("auto_tasks");
            std::fs::create_dir_all(&definitions).unwrap();
            for (name, enabled) in [("skill-validation", true), ("disabled-validation", false)] {
                std::fs::write(
                    definitions.join(format!("{name}.yaml")),
                    format!(
                        "schemaVersion: 1\nname: {name}\nenabled: {enabled}\nschedule:\n  every_minutes: 60\ntemplate:\n  title: Validate fixture\n  crew: ' grok '\n"
                    ),
                )
                .unwrap();
            }
            let server = fixture.server(false);
            let view = super::support::json_ok(
                server.get("/api/config/effective?workspace=ws_http_fixture"),
            );
            let crews = view["crews"].as_array().unwrap();
            for (name, expected) in [
                (
                    "haiku",
                    json!([
                        "workflow.low_complexity_crews",
                        "workflow.purpose_crews.review"
                    ]),
                ),
                (
                    "opus",
                    json!([
                        "workflow.default_crew",
                        "workflow.hard_complexity_crews",
                        "workflow.purpose_crews.final_recovery",
                        "workflow.xhard_complexity_crews"
                    ]),
                ),
                (
                    "sol",
                    json!([
                        "workflow.medium_complexity_crews",
                        "workflow.purpose_crews.final_recovery"
                    ]),
                ),
                ("grok", json!(["auto-task skill-validation"])),
            ] {
                let crew = crews.iter().find(|crew| crew["name"] == name).unwrap();
                assert_eq!(
                    crew["referenced_by"], expected,
                    "effective references for {name}"
                );
            }
        },
    );
}

#[test]
fn workspace_file_views_and_writes_admit_global_crews() {
    isolated(
        "guards::workspace_file_views_and_writes_admit_global_crews",
        || {
            let fixture = Fixture::new();
            let global_path = fixture.global.join("config.toml");
            let mut global = std::fs::read_to_string(&global_path).unwrap();
            global.push_str(concat!(
                "\n[workflow]\ndefault_crew = \"x\"\nbase_branch = \"global-branch\"\n",
                "\n[crews.x]\nprovider = \"codex\"\nmodel = \"global-model\"\n",
            ));
            std::fs::write(&global_path, global).unwrap();
            let path = fixture.work.join("config.toml");
            let workspace = "[workflow]\nlow_complexity_crews = [\"x\"]\n";
            std::fs::write(&path, workspace).unwrap();
            let server = fixture.server(true);
            let url = "/api/config/file?scope=workspace&workspace=ws_http_fixture";
            let shown = super::support::json_ok(server.get(url));
            let displayed_path = shown["file"]["path"].as_str().unwrap();
            assert!(displayed_path.ends_with("/repo/.orbit/config.toml"));
            let rows = shown["sections"]
                .as_array()
                .unwrap()
                .iter()
                .flat_map(|section| section["keys"].as_array().unwrap())
                .collect::<Vec<_>>();
            let pool = rows
                .iter()
                .find(|row| row["key"] == "workflow.low_complexity_crews")
                .unwrap();
            assert_eq!(pool["value"], json!(["x"]));
            assert_eq!(pool["source"]["layer"], "workspace");
            let branch = rows
                .iter()
                .find(|row| row["key"] == "workflow.base_branch")
                .unwrap();
            assert_eq!(branch["state"], "default");
            assert_ne!(
                branch["value"], "global-branch",
                "file values remain scoped"
            );
            let default_crew = rows
                .iter()
                .find(|row| row["key"] == "workflow.default_crew")
                .unwrap();
            assert_ne!(
                default_crew["value"], "x",
                "global default selection is not a scoped setting"
            );

            std::fs::write(
                &path,
                format!("{workspace}\n[crews.x]\nmodel = \"workspace-model\"\n"),
            )
            .unwrap();
            super::support::json_ok(server.get(url));
            let written = super::support::json_ok(server.send(
                "PUT",
                "/api/config/keys/workflow.base_branch?workspace=ws_http_fixture",
                json!({"value":"workspace-branch", "scope":"workspace"}),
            ));
            assert_eq!(written["new_value"], "workspace-branch");
            // Read through the file endpoint again, proving the accepted write
            // leaves a usable scoped view rather than merely returning success.
            let after = super::support::json_ok(server.get(url));
            assert!(
                after["sections"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .flat_map(|section| section["keys"].as_array().unwrap())
                    .any(|row| row["key"] == "workflow.base_branch"
                        && row["value"] == "workspace-branch")
            );

            std::fs::write(&path, "[workflow]\nlow_complexity_crews = [\"missing\"]\n").unwrap();
            let failed = server.get(url);
            assert_eq!(failed.status().as_u16(), 400);
            let error = failed.json::<Value>().unwrap();
            let reason = error["error"].as_str().unwrap();
            assert!(reason.contains("workflow.low_complexity_crews"), "{error}");
            assert!(reason.contains("missing"), "{error}");
            assert!(
                reason.contains(displayed_path),
                "file errors retain the path: {error}"
            );
        },
    );
}

#[test]
fn config_key_admission_refuses_invalid_writes_and_preserves_types() {
    isolated(
        "guards::config_key_admission_refuses_invalid_writes_and_preserves_types",
        || {
            let fixture = Fixture::new();
            let config = fixture.work.join("config.toml");
            std::fs::write(&config, "# fixture\n").unwrap();
            let server = fixture.server(true);
            for (key, value, expected_error) in [
                ("workflow.base_brunch", json!("main"), None),
                ("execution.codex.sandbox", json!("wide-open"), None),
                ("decision_channel.enabled", json!("true"), None),
                (
                    "completion.hold",
                    json!([{"name":"Review","tags":[null]}]),
                    Some("TOML has no null value"),
                ),
                (
                    "review.minutes",
                    json!(u64::MAX),
                    Some("integer is outside the signed 64-bit range"),
                ),
            ] {
                let before = std::fs::read(&config).unwrap();
                let response = server.send(
                    "PUT",
                    &format!("/api/config/keys/{key}?workspace=ws_http_fixture"),
                    json!({"value":value}),
                );
                assert_eq!(
                    response.status().as_u16(),
                    400,
                    "admission must refuse {key}"
                );
                let error = response.json::<Value>().unwrap();
                assert!(error["error"].is_string());
                if let Some(expected_error) = expected_error {
                    assert!(
                        error["error"].as_str().unwrap().contains(expected_error),
                        "{error}"
                    );
                }
                if key == "workflow.base_brunch" {
                    let expected = orbit_core::app::config::set_key(
                        &fixture.runtime,
                        key,
                        &json!("main"),
                        orbit_core::app::config::ConfigScope::Workspace,
                        orbit_core::app::config::ConfigWriteInit::RequireExisting,
                    )
                    .unwrap_err();
                    let message = match expected {
                        orbit_common::OrbitError::InvalidInput(message)
                        | orbit_common::OrbitError::InvalidInputDiagnostic { message, .. } => {
                            message
                        }
                        other => panic!("key admission error: {other}"),
                    };
                    assert_eq!(error["error"], message, "CLI and HTTP share key admission");
                }
                assert_eq!(
                    std::fs::read(&config).unwrap(),
                    before,
                    "refused config write must be byte-identical"
                );
            }
            let written = super::support::json_ok(server.send(
                "PUT",
                "/api/config/keys/decision_channel.enabled?workspace=ws_http_fixture",
                json!({"value":true}),
            ));
            assert_eq!(written["old_value"], false);
            assert_eq!(written["new_value"], true);
            assert!(
                written["rows"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|row| row["key"] == "decision_channel.enabled" && row["value"] == true)
            );
            let read = super::support::json_ok(
                server.get("/api/config/effective?workspace=ws_http_fixture"),
            );
            let row = read["sections"]
                .as_array()
                .unwrap()
                .iter()
                .flat_map(|section| section["keys"].as_array().unwrap())
                .find(|row| row["key"] == "decision_channel.enabled")
                .unwrap();
            assert_eq!(
                row["value"], true,
                "a boolean config write stays a boolean on HTTP readback"
            );
            assert_eq!(row["source"]["layer"], "workspace");

            let rules = json!([{"name":"Review \"before landing\"", "tags":["security","docs"]}]);
            let written = super::support::json_ok(server.send(
                "PUT",
                "/api/config/keys/completion.hold?workspace=ws_http_fixture",
                json!({"value":rules}),
            ));
            assert_eq!(written["new_value"], rules);

            let effective_keys = read["sections"]
                .as_array()
                .unwrap()
                .iter()
                .flat_map(|section| section["keys"].as_array().unwrap())
                .collect::<Vec<_>>();
            for key in ["machine.id", "machine.task_prefix"] {
                let row = effective_keys
                    .iter()
                    .find(|row| row["key"] == key)
                    .unwrap_or_else(|| panic!("effective view includes {key}"));
                assert_eq!(row["settable"], false, "effective write status for {key}");
            }
            let catalog =
                super::support::json_ok(server.get("/api/config/keys?workspace=ws_http_fixture"));
            assert_eq!(
                catalog
                    .as_object()
                    .expect("catalog object")
                    .keys()
                    .map(String::as_str)
                    .collect::<Vec<_>>(),
                ["keys", "sections", "crew_fields"]
            );
            let catalog_keys = catalog["keys"].as_array().unwrap();
            assert!(!catalog_keys.is_empty());
            assert!(
                catalog["sections"]
                    .as_array()
                    .is_some_and(|sections| !sections.is_empty())
            );
            assert!(
                catalog["crew_fields"]
                    .as_array()
                    .is_some_and(|fields| !fields.is_empty())
            );
            let review_timing = catalog_keys
                .iter()
                .find(|row| row["key"] == "review.timing")
                .expect("key catalog includes review.timing");
            assert_eq!(review_timing["value_type"], "string");
            assert!(review_timing.get("type").is_none());
            assert!(
                review_timing["options"]
                    .as_array()
                    .is_some_and(|options| !options.is_empty())
            );
            assert!(review_timing["section_title"].is_string());
            assert_eq!(review_timing["settable"], true);
            for key in ["machine.id", "machine.task_prefix"] {
                let row = catalog_keys
                    .iter()
                    .find(|row| row["key"] == key)
                    .unwrap_or_else(|| panic!("key catalog includes {key}"));
                assert_eq!(row["settable"], false, "catalog write status for {key}");
            }

            // [ORB-13992] The Config tab reports both review layers with
            // their sources, as `orbit config show` and `orbit doctor` do.
            super::support::json_ok(server.send(
                "PUT",
                "/api/config/keys/review.timing?workspace=ws_http_fixture",
                json!({"value":"before_pr"}),
            ));
            let review = &super::support::json_ok(
                server.get("/api/config/effective?workspace=ws_http_fixture"),
            )["review"];
            assert_eq!(review["before_pr"]["enabled"], true, "{review}");
            assert_eq!(review["before_pr"]["source"], "workspace", "{review}");
            assert_eq!(review["before_pr"]["minutes"], 30, "{review}");
            assert_eq!(review["after_landing"]["enabled"], false, "{review}");
            assert!(review["after_landing"]["source"].is_string(), "{review}");
            assert!(review["before_pr"]["line"].is_string(), "{review}");
        },
    );
}

#[test]
fn config_key_global_admission_and_dashboard_audit_stay_intact() {
    isolated(
        "guards::config_key_global_admission_and_dashboard_audit_stay_intact",
        || {
            use orbit_core::app::config::{self, ConfigScope, ConfigWriteInit};
            let fixture = Fixture::new();
            let global_path = fixture.global.join("config.toml");
            let global = format!(
                "{}\n[workflow.resource_throttle]\ncpu_resume_percent = 70\n",
                std::fs::read_to_string(&global_path).unwrap()
            );
            std::fs::write(&global_path, &global).unwrap();
            let workspace = "[workflow.resource_throttle]\ncpu_high_percent = 80\n";
            std::fs::write(fixture.work.join("config.toml"), workspace).unwrap();
            let url = "/api/config/keys/workflow.resource_throttle.cpu_resume_percent?workspace=ws_http_fixture";
            let server = fixture.server(true);
            let expected = config::set_key(
                &fixture.runtime,
                "workflow.resource_throttle.cpu_resume_percent",
                &json!(85),
                ConfigScope::Global,
                ConfigWriteInit::RequireExisting,
            )
            .unwrap_err();
            let orbit_common::OrbitError::InvalidInput(message) = expected else {
                panic!("layer admission error")
            };
            let refused = server.send("PUT", url, json!({"value":85,"scope":"global"}));
            assert_eq!(refused.status().as_u16(), 400);
            assert_eq!(refused.json::<Value>().unwrap()["error"], message);
            assert_eq!(std::fs::read_to_string(&global_path).unwrap(), global);
            let written = super::support::json_ok(server.send(
                "PUT",
                url,
                json!({"value":60,"scope":"global"}),
            ));
            assert_eq!(written["old_value"], 70);
            assert_eq!(written["new_value"], 60);
            assert_eq!(written["scope"], "global");
            assert!(
                written["rows"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(
                        |row| row["key"] == "workflow.resource_throttle.cpu_resume_percent"
                            && row["value"] == 60
                    )
            );
            let events = orbit_core::app::audit::list_audit_events_filtered(
                fixture.runtime.stored(),
                &orbit_core::test_support::fixture_store::AuditEventFilter::default(),
            )
            .unwrap();
            assert!(
                events.iter().any(|event| {
                    event.target_type.as_deref() == Some("config.set")
                        && event.arguments_json.as_deref().is_some_and(|raw| {
                            let args: Value = serde_json::from_str(raw).unwrap();
                            args["old_value"] == 70 && args["new_value"] == 60
                        })
                }),
                "dashboard audit retains both values"
            );
            let before = std::fs::read(&global_path).unwrap();
            let agent_server = fixture.server(false);
            let denied = agent_server.send("PUT", url, json!({"value":65,"scope":"global"}));
            assert_eq!(denied.status().as_u16(), 403);
            let denied = denied.json::<Value>().unwrap();
            assert_eq!(denied["code"], "authorization_denied");
            assert_eq!(denied["operation"], "config.set");
            assert_eq!(std::fs::read(&global_path).unwrap(), before);
            assert_eq!(
                std::fs::read_to_string(fixture.work.join("config.toml")).unwrap(),
                workspace
            );
        },
    );
}

#[test]
fn guarded_config_delete_preserves_effective_value_and_keeps_single_delete_unconditional() {
    isolated(
        "guards::guarded_config_delete_preserves_effective_value_and_keeps_single_delete_unconditional",
        || {
            let fixture = Fixture::new();
            let global_path = fixture.global.join("config.toml");
            let workspace_path = fixture.work.join("config.toml");
            let base_global = std::fs::read_to_string(&global_path).unwrap();
            let write_global = |extra: &str| {
                std::fs::write(&global_path, format!("{base_global}\n{extra}")).unwrap();
            };
            let row_for = |view: &Value, key: &str| -> Value {
                view["sections"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .flat_map(|section| section["keys"].as_array().unwrap())
                    .find(|row| row["key"] == key)
                    .cloned()
                    .unwrap_or_else(|| panic!("missing effective config row for {key}"))
            };
            let row_is_fallback_preserving = |row: &Value| -> bool {
                row["source"]["layer"] == "workspace"
                    && !row["fallback"].is_null()
                    && row["value"] == row["fallback"]["value"]
            };

            write_global(concat!(
                "[workflow]\nbase_branch = \"global-main\"\n",
                "[execution.codex]\nsandbox = \"danger-full-access\"\n",
            ));
            std::fs::write(
                &workspace_path,
                concat!(
                    "[workflow]\nbase_branch = \"global-main\"\n",
                    "[execution.codex]\nsandbox = \"workspace-write\"\n",
                ),
            )
            .unwrap();

            let server = fixture.server(true);
            let effective = super::support::json_ok(
                server.get("/api/config/effective?workspace=ws_http_fixture"),
            );
            let branch_row = row_for(&effective, "workflow.base_branch");
            assert!(
                row_is_fallback_preserving(&branch_row),
                "matching global fallback must be removable: {branch_row}"
            );
            let sandbox_row = row_for(&effective, "execution.codex.sandbox");
            assert!(
                row_is_fallback_preserving(&sandbox_row),
                "replace-only execution key matching built-in fallback must be removable: {sandbox_row}"
            );

            // 1. Stale read: global changes after the UI read, so base_branch is now a meaningful override.
            write_global(concat!(
                "[workflow]\nbase_branch = \"changed-global\"\n",
                "[execution.codex]\nsandbox = \"danger-full-access\"\n",
            ));
            let ws_before = std::fs::read(&workspace_path).unwrap();
            let refused_global_drift = server.send(
                "DELETE",
                "/api/config/keys/workflow.base_branch?scope=workspace&preserve_effective=true&workspace=ws_http_fixture",
                json!({}),
            );
            assert_eq!(refused_global_drift.status().as_u16(), 409);
            let body: Value = refused_global_drift.json().unwrap();
            assert_eq!(body["code"], "effective_value_would_change");
            assert_eq!(
                std::fs::read(&workspace_path).unwrap(),
                ws_before,
                "refused guarded delete must not modify workspace config"
            );
            let after_global_drift = super::support::json_ok(
                server.get("/api/config/effective?workspace=ws_http_fixture"),
            );
            assert!(!row_is_fallback_preserving(&row_for(
                &after_global_drift,
                "workflow.base_branch"
            )));

            // 2. Replace-only security key: workspace equals built-in while global differs -> guarded delete succeeds.
            let removed_sandbox = super::support::json_ok(server.send(
                "DELETE",
                "/api/config/keys/execution.codex.sandbox?scope=workspace&preserve_effective=true&workspace=ws_http_fixture",
                json!({}),
            ));
            assert_eq!(removed_sandbox["old_value"], "workspace-write");
            assert_eq!(removed_sandbox["new_value"], "workspace-write");

            // 3. Replace-only security key matching global (but not built-in) must be refused because fallback is built-in.
            write_global(concat!(
                "[workflow]\nbase_branch = \"global-main\"\n",
                "[execution.codex]\nsandbox = \"read-only\"\n",
            ));
            std::fs::write(
                &workspace_path,
                concat!(
                    "[workflow]\nbase_branch = \"global-main\"\n",
                    "[execution.codex]\nsandbox = \"read-only\"\n",
                ),
            )
            .unwrap();
            let effective_sec = super::support::json_ok(
                server.get("/api/config/effective?workspace=ws_http_fixture"),
            );
            assert!(
                !row_is_fallback_preserving(&row_for(&effective_sec, "execution.codex.sandbox")),
                "replace-only key whose value equals global but differs from built-in is not fallback-preserving"
            );
            let refused_sec = server.send(
                "DELETE",
                "/api/config/keys/execution.codex.sandbox?scope=workspace&preserve_effective=true&workspace=ws_http_fixture",
                json!({}),
            );
            assert_eq!(refused_sec.status().as_u16(), 409);
            assert_eq!(
                refused_sec.json::<Value>().unwrap()["code"],
                "effective_value_would_change"
            );

            // 4. Matching ordinary key succeeds under guarded delete and preserves effective value.
            let removed_branch = super::support::json_ok(server.send(
                "DELETE",
                "/api/config/keys/workflow.base_branch?scope=workspace&preserve_effective=true&workspace=ws_http_fixture",
                json!({}),
            ));
            assert_eq!(removed_branch["old_value"], "global-main");
            assert_eq!(removed_branch["new_value"], "global-main");

            // 5. Stale workspace edit: workspace changes before guarded delete -> refused.
            std::fs::write(
                &workspace_path,
                "[workflow]\nbase_branch = \"workspace-only\"\n",
            )
            .unwrap();
            let ws_override = std::fs::read(&workspace_path).unwrap();
            let refused_ws_drift = server.send(
                "DELETE",
                "/api/config/keys/workflow.base_branch?scope=workspace&preserve_effective=true&workspace=ws_http_fixture",
                json!({}),
            );
            assert_eq!(refused_ws_drift.status().as_u16(), 409);
            assert_eq!(std::fs::read(&workspace_path).unwrap(), ws_override);

            // 6. Unknown fallback (crew field whose removal leaves no valid fallback) -> refused and preserved.
            std::fs::write(
                &workspace_path,
                concat!(
                    "[workflow]\nbase_branch = \"workspace-only\"\ndefault_crew = \"ws_only\"\n",
                    "[crews.ws_only]\nprovider = \"claude\"\nmodel = \"opus\"\n",
                ),
            )
            .unwrap();
            let effective_crew = super::support::json_ok(
                server.get("/api/config/effective?workspace=ws_http_fixture"),
            );
            assert!(
                effective_crew["crews"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|crew| crew["name"] == "ws_only"),
                "workspace crew must be active in effective config: {effective_crew}"
            );

            // Dotted crew names keep their full name and fields without
            // colliding on the prefix before `.`.
            std::fs::write(
                &workspace_path,
                concat!(
                    "[workflow]\nbase_branch = \"workspace-only\"\ndefault_crew = \"gpt-5.4\"\n",
                    "[crews.\"gpt-5.3\"]\nprovider = \"codex\"\nmodel = \"gpt-5.3\"\n",
                    "[crews.\"gpt-5.4\"]\nprovider = \"claude\"\nmodel = \"gpt-5.4\"\n",
                ),
            )
            .unwrap();
            let dotted_effective = super::support::json_ok(
                server.get("/api/config/effective?workspace=ws_http_fixture"),
            );
            let dotted_crews = dotted_effective["crews"].as_array().unwrap();
            let c53 = dotted_crews
                .iter()
                .find(|crew| crew["name"] == "gpt-5.3")
                .unwrap_or_else(|| panic!("missing gpt-5.3: {dotted_effective}"));
            assert_eq!(c53["provider"], "codex", "{c53}");
            assert_eq!(c53["model"], "gpt-5.3", "{c53}");
            let c54 = dotted_crews
                .iter()
                .find(|crew| crew["name"] == "gpt-5.4")
                .unwrap_or_else(|| panic!("missing gpt-5.4: {dotted_effective}"));
            assert_eq!(c54["provider"], "claude", "{c54}");
            assert_eq!(c54["model"], "gpt-5.4", "{c54}");
            assert!(
                !dotted_crews.iter().any(|crew| crew["name"] == "gpt-5"),
                "dotted crews must not collapse into gpt-5: {dotted_effective}"
            );

            std::fs::write(
                &workspace_path,
                concat!(
                    "[workflow]\nbase_branch = \"workspace-only\"\ndefault_crew = \"ws_only\"\n",
                    "[crews.ws_only]\nprovider = \"claude\"\nmodel = \"opus\"\n",
                ),
            )
            .unwrap();
            let ws_with_crew = std::fs::read(&workspace_path).unwrap();
            let refused_unknown = server.send(
                "DELETE",
                "/api/config/keys/crews.ws_only.model?scope=workspace&preserve_effective=true&workspace=ws_http_fixture",
                json!({}),
            );
            let unknown_status = refused_unknown.status().as_u16();
            let unknown_body: Value = refused_unknown.json().unwrap();
            assert_eq!(unknown_status, 409, "unexpected response: {unknown_body}");
            assert_eq!(unknown_body["code"], "unknown_fallback");
            assert_eq!(std::fs::read(&workspace_path).unwrap(), ws_with_crew);

            // 7. Explicit single-key DELETE (without preserve_effective) stays unconditional.
            let cleared = super::support::json_ok(server.send(
                "DELETE",
                "/api/config/keys/workflow.base_branch?scope=workspace&workspace=ws_http_fixture",
                json!({}),
            ));
            assert_eq!(cleared["old_value"], "workspace-only");
            assert_eq!(cleared["new_value"], "global-main");
        },
    );
}

#[test]
fn guarded_config_delete_refuses_after_a_concurrent_global_write_wins_the_fallback() {
    isolated(
        "guards::guarded_config_delete_refuses_after_a_concurrent_global_write_wins_the_fallback",
        || {
            use std::time::{Duration, Instant};

            let fixture = Fixture::new();
            let global_path = fixture.global.join("config.toml");
            let workspace_path = fixture.work.join("config.toml");
            let base_global = std::fs::read_to_string(&global_path).unwrap();
            std::fs::write(
                &global_path,
                format!("{base_global}\n[workflow]\nbase_branch = \"global-main\"\n"),
            )
            .unwrap();
            std::fs::write(
                &workspace_path,
                "[workflow]\nbase_branch = \"global-main\"\n",
            )
            .unwrap();
            let gate = fixture.path("config-write-gate");
            std::fs::create_dir_all(&gate).unwrap();
            let gate_file = |point: &str, kind: &str| {
                std::fs::write(gate.join(format!("{point}.{kind}")), b"x").unwrap();
            };
            let reached = |point: &str| gate.join(format!("{point}.reached")).exists();
            let server = fixture
                .server_with_envs(true, &[("ORBIT_TEST_CONFIG_WRITE_GATE", gate.as_os_str())]);
            gate_file("global-before-save", "armed");
            gate_file("workspace-fallback-lock", "armed");
            let ws_before = std::fs::read(&workspace_path).unwrap();

            std::thread::scope(|scope| {
                // The global PUT validates, then holds at its save decision.
                let global_put = scope.spawn(|| {
                    server.send(
                        "PUT",
                        "/api/config/keys/workflow.base_branch?workspace=ws_http_fixture",
                        json!({"value": "changed-global", "scope": "global"}),
                    )
                });
                let deadline = Instant::now() + Duration::from_secs(30);
                while !reached("global-before-save") {
                    assert!(
                        Instant::now() < deadline,
                        "global PUT never reached its save decision"
                    );
                    std::thread::sleep(Duration::from_millis(10));
                }
                // The guarded DELETE starts while the global write holds its
                // decision. It must wait on the global fallback rather than
                // validate against the not-yet-replaced global file. Release
                // the global write once the DELETE asks for that lock (or has
                // already answered, as an unguarded delete does).
                let guarded_delete = scope.spawn(|| {
                    server.send(
                        "DELETE",
                        "/api/config/keys/workflow.base_branch?scope=workspace&preserve_effective=true&workspace=ws_http_fixture",
                        json!({}),
                    )
                });
                while !reached("workspace-fallback-lock") && !guarded_delete.is_finished() {
                    assert!(
                        Instant::now() < deadline,
                        "guarded DELETE neither requested the global lock nor answered"
                    );
                    std::thread::sleep(Duration::from_millis(10));
                }
                gate_file("global-before-save", "release");

                let put = super::support::json_ok(global_put.join().unwrap());
                assert_eq!(
                    put["new_value"], "global-main",
                    "workspace still overrides: {put}"
                );
                let refused = guarded_delete.join().unwrap();
                assert_eq!(
                    refused.status().as_u16(),
                    409,
                    "a guarded delete must not erase an override whose global fallback changed"
                );
                let body: Value = refused.json().unwrap();
                assert_eq!(body["code"], "effective_value_would_change", "{body}");
            });

            assert_eq!(
                std::fs::read(&workspace_path).unwrap(),
                ws_before,
                "refused guarded delete must keep the workspace override"
            );
            assert!(
                std::fs::read_to_string(&global_path)
                    .unwrap()
                    .contains("changed-global")
            );
        },
    );
}

#[test]
fn guarded_config_delete_refuses_when_only_plugin_enablement_would_remain() {
    isolated(
        "guards::guarded_config_delete_refuses_when_only_plugin_enablement_would_remain",
        || {
            let fixture = Fixture::new();
            let global_path = fixture.global.join("config.toml");
            let workspace_path = fixture.work.join("config.toml");
            let base_global = std::fs::read_to_string(&global_path).unwrap();
            std::fs::write(
                &global_path,
                format!("{base_global}\n[execution.codex]\nsandbox = \"danger-full-access\"\n"),
            )
            .unwrap();
            // A dotted key lives in an implicit table that serialization drops
            // once emptied, leaving a file that is no longer a policy layer.
            std::fs::write(
                &workspace_path,
                concat!(
                    "execution.codex.sandbox = \"workspace-write\"\n",
                    "[plugin_enablement]\n",
                ),
            )
            .unwrap();

            let server = fixture.server(true);
            let before = std::fs::read(&workspace_path).unwrap();
            let refused = server.send(
                "DELETE",
                "/api/config/keys/execution.codex.sandbox?scope=workspace&preserve_effective=true&workspace=ws_http_fixture",
                json!({}),
            );
            let status = refused.status().as_u16();
            let body: Value = refused.json().unwrap();
            assert_eq!(status, 409, "unexpected response: {body}");
            assert_eq!(body["code"], "effective_value_would_change");
            assert_eq!(
                std::fs::read(&workspace_path).unwrap(),
                before,
                "refused guarded delete must not modify workspace config"
            );
        },
    );
}

#[test]
fn guarded_config_delete_refuses_plugin_only_policy_when_staged_reload_would_fail() {
    isolated(
        "guards::guarded_config_delete_refuses_plugin_only_policy_when_staged_reload_would_fail",
        || {
            let fixture = Fixture::new();
            let global_path = fixture.global.join("config.toml");
            let workspace_path = fixture.work.join("config.toml");
            let base_global = std::fs::read_to_string(&global_path).unwrap();
            // TOML-valid but unsupported. The workspace layer masks it, so
            // the current layered config loads; the reload after the guarded
            // delete discards the toggle-only workspace file and would reject it.
            std::fs::write(
                &global_path,
                format!("{base_global}\n[execution.codex]\nsandbox = \"not-a-sandbox\"\n"),
            )
            .unwrap();
            std::fs::write(
                &workspace_path,
                concat!(
                    "execution.codex.sandbox = \"workspace-write\"\n",
                    "[plugin_enablement]\n",
                ),
            )
            .unwrap();

            let server = fixture.server(true);
            let before = std::fs::read(&workspace_path).unwrap();
            let refused = server.send(
                "DELETE",
                "/api/config/keys/execution.codex.sandbox?scope=workspace&preserve_effective=true&workspace=ws_http_fixture",
                json!({}),
            );
            let status = refused.status().as_u16();
            let body: Value = refused.json().unwrap();
            assert_eq!(status, 409, "unexpected response: {body}");
            assert_eq!(body["code"], "effective_value_would_change");
            assert_eq!(
                std::fs::read(&workspace_path).unwrap(),
                before,
                "refused guarded delete must not modify workspace config"
            );
        },
    );
}

#[test]
fn trusted_host_admits_only_a_listed_tailscale_login_and_its_https_origin() {
    isolated(
        "guards::trusted_host_admits_only_a_listed_tailscale_login_and_its_https_origin",
        || {
            let fixture = Fixture::new();
            let config = fixture.global.join("config.toml");
            let base = std::fs::read_to_string(&config).unwrap();

            // Hosts without logins refuse startup, naming the missing key.
            std::fs::write(
                &config,
                format!("{base}\n[machine.web]\ntrusted_hosts = [\"dash.tailnet.ts.net\"]\n"),
            )
            .unwrap();
            let args = orbit_web::ServeArgs {
                host: "127.0.0.1".parse().unwrap(),
                port: 0,
                no_open: true,
                global: true,
                workspace: None,
                operator: false,
            };
            let Err(refused) = orbit_web::serve_from_env(
                args,
                Some(&fixture.global),
                &orbit_common::Env::capture(),
            ) else {
                panic!("trusted hosts without logins must refuse startup");
            };
            assert!(
                refused.to_string().contains("machine.web.trusted_logins"),
                "{refused}"
            );

            let mut text = base;
            text.push_str(
                "\n[machine.web]\ntrusted_hosts = [\"Dash.Tailnet.ts.net\"]\n\
                 trusted_logins = [\"alice@example.com\"]\n",
            );
            std::fs::write(&config, text).unwrap();
            let server = fixture.server(false);
            let host = "dash.tailnet.ts.net";
            let origin = "https://dash.tailnet.ts.net";
            let task = json!({"title":"Trusted host fixture", "description":"HTTP guard check",
                "acceptance_criteria":["Admit a listed login"], "complexity":"low"});
            let send = |method: &str, path: &str, headers: &[(&str, &str)]| {
                let mut request = server.request(method, path);
                if method == "POST" {
                    request = request.json(&task);
                }
                for (name, value) in headers {
                    request = request.header(*name, *value);
                }
                request.send().unwrap()
            };
            let api = "/api/tasks?workspace=ws_http_fixture";
            let login = ("tailscale-user-login", "alice@example.com");

            for (method, path, headers) in [
                ("GET", api, vec![("host", host), login]),
                ("GET", api, vec![("host", "DASH.tailnet.ts.net:443"), login]),
                ("GET", api, vec![("host", host), ("origin", origin), login]),
                ("POST", api, vec![("host", host), ("origin", origin), login]),
                ("GET", "/", vec![("host", host), login]),
                ("GET", "/", vec![("host", host), ("origin", origin), login]),
            ] {
                let response = send(method, path, &headers);
                assert!(
                    response.status().is_success(),
                    "{method} {path} {headers:?}: {}",
                    response.status()
                );
            }

            for path in ["/", "/static/dashboard.css"] {
                for site in ["cross-site", "same-site", "unexpected"] {
                    let response = send(
                        "GET",
                        path,
                        &[("host", host), login, ("sec-fetch-site", site)],
                    );
                    assert_eq!(response.status().as_u16(), 403, "{path} {site}");
                    assert_eq!(refusal_body(response), cross_origin_refusal());
                }
                let response = send(
                    "GET",
                    path,
                    &[
                        ("host", host),
                        login,
                        ("sec-fetch-site", "same-origin"),
                        ("sec-fetch-site", "cross-site"),
                    ],
                );
                assert_eq!(response.status().as_u16(), 403, "{path} duplicate metadata");
                for site in ["same-origin", "none"] {
                    assert!(
                        send(
                            "GET",
                            path,
                            &[("host", host), login, ("sec-fetch-site", site)]
                        )
                        .status()
                        .is_success(),
                        "{path} {site}"
                    );
                }
                assert!(
                    send("GET", path, &[("host", host), login])
                        .status()
                        .is_success()
                );
                assert!(
                    send(
                        "GET",
                        path,
                        &[("host", "localhost"), ("sec-fetch-site", "cross-site")]
                    )
                    .status()
                    .is_success(),
                    "loopback {path}"
                );
            }

            let refused = [
                ("GET", api, vec![("host", host)]),
                ("GET", "/", vec![("host", host)]),
                ("GET", api, vec![("host", host), login, login]),
                ("GET", "/", vec![("host", host), login, login]),
                (
                    "GET",
                    api,
                    vec![
                        ("host", host),
                        ("tailscale-user-login", "mallory@example.com"),
                    ],
                ),
                (
                    "GET",
                    "/",
                    vec![
                        ("host", host),
                        ("tailscale-user-login", "mallory@example.com"),
                    ],
                ),
                ("POST", api, vec![("host", host), login]),
                (
                    "POST",
                    api,
                    vec![
                        ("host", host),
                        ("origin", "http://dash.tailnet.ts.net"),
                        login,
                    ],
                ),
                (
                    "GET",
                    "/",
                    vec![
                        ("host", host),
                        ("origin", "http://dash.tailnet.ts.net"),
                        login,
                    ],
                ),
                (
                    "POST",
                    api,
                    vec![
                        ("host", host),
                        ("origin", "https://other.tailnet.ts.net"),
                        login,
                    ],
                ),
                (
                    "GET",
                    api,
                    vec![
                        ("host", host),
                        ("origin", "https://dash.tailnet.ts.net:8443"),
                        login,
                    ],
                ),
                (
                    "GET",
                    "/",
                    vec![
                        ("host", host),
                        ("origin", "https://attacker.example"),
                        login,
                    ],
                ),
                (
                    "GET",
                    api,
                    vec![("host", host), ("sec-fetch-site", "cross-site"), login],
                ),
                (
                    "GET",
                    api,
                    vec![("host", "dash.tailnet.ts.net:7878"), login],
                ),
                ("GET", api, vec![("host", "other.tailnet.ts.net"), login]),
                ("POST", api, vec![("origin", origin), login]),
            ];
            for (method, path, headers) in &refused {
                let response = send(method, path, headers);
                assert_eq!(
                    response.status().as_u16(),
                    403,
                    "{method} {path} {headers:?}"
                );
                assert_eq!(
                    refusal_body(response),
                    cross_origin_refusal(),
                    "{method} {path} {headers:?}"
                );
            }
        },
    );
}

#[test]
fn dotted_crews_are_editable_and_deletable_without_affecting_same_prefix_crews() {
    isolated(
        "guards::dotted_crews_are_editable_and_deletable_without_affecting_same_prefix_crews",
        || {
            let fixture = Fixture::new();
            let global_path = fixture.global.join("config.toml");
            let workspace_path = fixture.work.join("config.toml");

            let base_global = std::fs::read_to_string(&global_path).unwrap();
            std::fs::write(
                &global_path,
                format!(
                    "{base_global}\n\
                     [workflow]\ndefault_crew = \"gpt-5.2.alt\"\n\
                     [crews.\"gpt-5.2\"]\nprovider = \"codex\"\nmodel = \"gpt-5.2\"\n\
                     [crews.\"gpt-5.2.alt\"]\nprovider = \"claude\"\nmodel = \"gpt-5.2.alt\"\n"
                ),
            )
            .unwrap();
            std::fs::write(
                &workspace_path,
                concat!(
                    "[workflow]\ndefault_crew = \"gpt-5.4\"\n\n",
                    "[crews.\"gpt-5\"]\nprovider = \"codex\"\nmodel = \"gpt-5\"\n\n",
                    "[crews.\"gpt-5.3\"]\nprovider = \"codex\"\nmodel = \"gpt-5.3\"\n\n",
                    "[crews.\"gpt-5.3.beta\"]\nprovider = \"claude\"\nmodel = \"gpt-5.3.beta\"\n\n",
                    "[crews.\"gpt-5.4\"]\nprovider = \"claude\"\nmodel = \"gpt-5.4\"\n",
                ),
            )
            .unwrap();
            let server = fixture.server(true);

            // Edit an existing quoted dotted crew via PUT /api/config/crews/:name.
            let edited = super::support::json_ok(server.send(
                "PUT",
                "/api/config/crews/gpt-5.3?workspace=ws_http_fixture",
                json!({
                    "scope": "workspace",
                    "fields": {
                        "provider": "codex",
                        "model": "gpt-5.3-codex",
                        "effort": "high",
                        "description": "Updated dotted crew"
                    }
                }),
            ));
            assert_eq!(edited["key"], "crews.gpt-5.3");
            assert_eq!(edited["new_value"]["name"], "gpt-5.3");
            assert_eq!(edited["new_value"]["model"], "gpt-5.3-codex");
            assert_eq!(edited["new_value"]["effort"], "high");

            // Also edit and unset a single field on the dotted crew via /api/config/keys/:key.
            let keyed_put = super::support::json_ok(server.send(
                "PUT",
                "/api/config/keys/crews.gpt-5.3.description?workspace=ws_http_fixture",
                json!({"value": "Key-edited dotted crew", "scope": "workspace"}),
            ));
            assert_eq!(keyed_put["new_value"], "Key-edited dotted crew");
            let keyed_del = super::support::json_ok(server.send(
                "DELETE",
                "/api/config/keys/crews.gpt-5.3.effort?scope=workspace&workspace=ws_http_fixture",
                json!({}),
            ));
            assert_eq!(keyed_del["old_value"], "high");
            assert_eq!(keyed_del["new_value"], Value::Null);

            let effective = super::support::json_ok(
                server.get("/api/config/effective?workspace=ws_http_fixture"),
            );
            let crews = effective["crews"].as_array().unwrap();
            let find_crew = |name: &str| {
                crews
                    .iter()
                    .find(|crew| crew["name"] == name)
                    .unwrap_or_else(|| panic!("missing {name}: {effective}"))
            };
            assert_eq!(find_crew("gpt-5.3")["model"], "gpt-5.3-codex");
            assert_eq!(
                find_crew("gpt-5.3")["description"],
                "Key-edited dotted crew"
            );
            assert_eq!(find_crew("gpt-5.3")["effort"], Value::Null);
            assert_eq!(find_crew("gpt-5")["model"], "gpt-5");
            assert_eq!(find_crew("gpt-5.3.beta")["model"], "gpt-5.3.beta");
            assert_eq!(find_crew("gpt-5.3.beta")["provider"], "claude");
            assert_eq!(find_crew("gpt-5.4")["model"], "gpt-5.4");

            // Deleting a referenced dotted crew is refused and preserves it.
            let refused = server.send(
                "DELETE",
                "/api/config/crews/gpt-5.4?scope=workspace&workspace=ws_http_fixture",
                json!({}),
            );
            assert_eq!(refused.status().as_u16(), 400);

            // Deleting an unreferenced dotted crew removes only that crew and leaves
            // same-prefix crews intact.
            super::support::json_ok(server.send(
                "DELETE",
                "/api/config/crews/gpt-5.3?scope=workspace&workspace=ws_http_fixture",
                json!({}),
            ));

            // Global owning layer: edit and delete a global dotted crew while its
            // same-prefix sibling keeps its original config.
            let global_edited = super::support::json_ok(server.send(
                "PUT",
                "/api/config/crews/gpt-5.2?workspace=ws_http_fixture",
                json!({
                    "scope": "global",
                    "fields": {
                        "provider": "codex",
                        "model": "gpt-5.2-updated"
                    }
                }),
            ));
            assert_eq!(global_edited["new_value"]["model"], "gpt-5.2-updated");
            super::support::json_ok(server.send(
                "DELETE",
                "/api/config/crews/gpt-5.2?scope=global&workspace=ws_http_fixture",
                json!({}),
            ));

            let after = super::support::json_ok(
                server.get("/api/config/effective?workspace=ws_http_fixture"),
            );
            let after_crews = after["crews"].as_array().unwrap();
            assert!(!after_crews.iter().any(|crew| crew["name"] == "gpt-5.3"));
            assert!(!after_crews.iter().any(|crew| crew["name"] == "gpt-5.2"));
            let find_after = |name: &str| {
                after_crews
                    .iter()
                    .find(|crew| crew["name"] == name)
                    .unwrap_or_else(|| panic!("missing {name}: {after}"))
            };
            assert_eq!(find_after("gpt-5")["model"], "gpt-5");
            assert_eq!(find_after("gpt-5.3.beta")["model"], "gpt-5.3.beta");
            assert_eq!(find_after("gpt-5.3.beta")["provider"], "claude");
            assert_eq!(find_after("gpt-5.4")["model"], "gpt-5.4");
            assert_eq!(find_after("gpt-5.2.alt")["model"], "gpt-5.2.alt");
            assert_eq!(find_after("gpt-5.2.alt")["provider"], "claude");
        },
    );
}

#[test]
fn config_writes_return_crew_env_warnings_for_keys_and_crews_and_omit_when_clean() {
    isolated(
        "guards::config_writes_return_crew_env_warnings_for_keys_and_crews_and_omit_when_clean",
        || {
            const PRESENT_SOURCE: &str = "FIXTURE_HTTP_CREW_ENV_PRESENT";
            const PRESENT_SECRET: &str = "fixture-http-secret-must-not-leak";
            const MISSING_KEY_SOURCE: &str = "FIXTURE_HTTP_CREW_ENV_MISSING_KEY";
            const MISSING_CREW_SOURCE: &str = "FIXTURE_HTTP_CREW_ENV_MISSING_CREW";

            let fixture = Fixture::new();
            let global_path = fixture.global.join("config.toml");
            let base_global = std::fs::read_to_string(&global_path).unwrap();
            std::fs::write(
                &global_path,
                format!(
                    "{base_global}\n\
                     [workflow]\ndefault_crew = \"sol-credits\"\n\
                     [crews.sol-credits]\nprovider = \"codex\"\nmodel = \"gpt-5\"\n"
                ),
            )
            .unwrap();
            let server = fixture.server_with_envs(
                true,
                &[(PRESENT_SOURCE, std::ffi::OsStr::new(PRESENT_SECRET))],
            );

            // PUT /api/config/keys/crews.<name>.env with an unset source returns warnings.
            let key_warned = super::support::json_ok(server.send(
                "PUT",
                "/api/config/keys/crews.sol-credits.env?workspace=ws_http_fixture",
                json!({
                    "scope": "global",
                    "value": [format!("OPENAI_API_KEY={MISSING_KEY_SOURCE}")]
                }),
            ));
            let warnings = key_warned["warnings"].as_array().unwrap();
            assert!(!warnings.is_empty(), "{key_warned}");
            assert!(
                warnings.iter().any(|warning| {
                    let text = warning.as_str().unwrap_or_default();
                    text.contains("sol-credits")
                        && text.contains(MISSING_KEY_SOURCE)
                        && text.contains("shell")
                }),
                "{key_warned}"
            );
            assert!(!key_warned.to_string().contains(PRESENT_SECRET));

            // PUT /api/config/keys/crews.<name>.env with a set source omits warnings.
            let key_clean = super::support::json_ok(server.send(
                "PUT",
                "/api/config/keys/crews.sol-credits.env?workspace=ws_http_fixture",
                json!({
                    "scope": "global",
                    "value": [format!("OPENAI_API_KEY={PRESENT_SOURCE}")]
                }),
            ));
            assert!(key_clean.get("warnings").is_none(), "{key_clean}");
            assert!(!key_clean.to_string().contains(PRESENT_SECRET));

            // PUT /api/config/crews/<name> (multi-field write) returns warnings for unset env.
            let crew_warned = super::support::json_ok(server.send(
                "PUT",
                "/api/config/crews/sol-credits?workspace=ws_http_fixture",
                json!({
                    "scope": "global",
                    "fields": {
                        "provider": "codex",
                        "model": "gpt-5",
                        "env": [format!("OPENAI_API_KEY={MISSING_CREW_SOURCE}")]
                    }
                }),
            ));
            let crew_warnings = crew_warned["warnings"].as_array().unwrap();
            assert!(!crew_warnings.is_empty(), "{crew_warned}");
            assert!(
                crew_warnings.iter().any(|warning| {
                    let text = warning.as_str().unwrap_or_default();
                    text.contains("sol-credits")
                        && text.contains(MISSING_CREW_SOURCE)
                        && text.contains("shell")
                }),
                "{crew_warned}"
            );

            // PUT /api/config/crews/<name> (single-field write) omits warnings when set.
            let crew_clean = super::support::json_ok(server.send(
                "PUT",
                "/api/config/crews/sol-credits?workspace=ws_http_fixture",
                json!({
                    "scope": "global",
                    "fields": {
                        "env": [format!("OPENAI_API_KEY={PRESENT_SOURCE}")]
                    }
                }),
            ));
            assert!(crew_clean.get("warnings").is_none(), "{crew_clean}");
        },
    );
}

#[test]
fn config_write_default_rights_requested_includes_task_id() {
    isolated(
        "guards::config_write_default_rights_requested_includes_task_id",
        || {
            let fixture = Fixture::new();
            std::fs::write(fixture.work.join("config.toml"), "# fixture\n").unwrap();
            let server = fixture.server(true);
            let url = "/api/config/keys/resident.default_rights?workspace=ws_http_fixture";
            let first = super::support::json_ok(server.send(
                "PUT",
                url,
                json!({"value": ["dispatch"], "scope": "workspace"}),
            ));
            assert_eq!(first["outcome"], "requested", "{first}");
            assert_eq!(first["deduplicated"], false, "{first}");
            assert!(first.get("warnings").is_none(), "{first}");
            let request_id = first["request_id"].as_str().unwrap();
            let task_id = first["task_id"].as_str().unwrap();
            assert!(!request_id.is_empty(), "{first}");
            assert!(!task_id.is_empty(), "{first}");

            let fetched = super::support::json_ok(server.get(&format!(
                "/api/decisions/{request_id}?task_id={task_id}&workspace=ws_http_fixture"
            )));
            assert_eq!(fetched["id"], request_id, "{fetched}");
            assert_eq!(fetched["task_id"], task_id, "{fetched}");

            let second = super::support::json_ok(server.send(
                "PUT",
                url,
                json!({"value": ["dispatch"], "scope": "workspace"}),
            ));
            assert_eq!(second["outcome"], "requested", "{second}");
            assert_eq!(second["request_id"], request_id, "{second}");
            assert_eq!(second["task_id"], task_id, "{second}");
            assert_eq!(second["deduplicated"], true, "{second}");
        },
    );
}
