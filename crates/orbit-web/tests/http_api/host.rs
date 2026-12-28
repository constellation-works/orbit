use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::time::{Duration, Instant};

use super::support::{Fixture, Server, isolated, json_ok};

fn write_host_entry(fixture: &Fixture, name: &str, machine_id: &str, prefix: &str, pad: usize) {
    let text = format!(
        "schema_version = 1\n# {}\n\n[[hosts]]\nname = \"{name}\"\nmachine_id = \"{machine_id}\"\nssh = \"{name}.example\"\ntask_prefix = \"{prefix}\"\n",
        "x".repeat(pad)
    );
    std::fs::write(fixture.global.join("hosts.toml"), text).unwrap();
}

fn get_hosts(origin: &str) -> Value {
    let client = reqwest::blocking::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(30))
        .build()
        .unwrap();
    json_ok(
        client
            .get(format!("{origin}/api/hosts?probe=false"))
            .send()
            .unwrap(),
    )
}

fn host_names(body: &Value) -> Vec<&str> {
    body["hosts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|host| host["name"].as_str().unwrap())
        .collect()
}

fn read_response_without_finishing_request_body(
    server: &Server,
    method: &str,
    path: &str,
) -> Value {
    let origin = &server.origin;
    let token = server.press_token();
    let authority = origin.strip_prefix("http://").unwrap();
    let mut stream = TcpStream::connect(authority).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    write!(
        stream,
        "{method} {path} HTTP/1.1\r\nHost: {authority}\r\nOrigin: {origin}\r\nX-Orbit-Press-Token: {token}\r\nContent-Type: application/json\r\nContent-Length: 1024\r\nConnection: close\r\n\r\n{{"
    )
    .unwrap();

    let mut response = Vec::new();
    let mut buffer = [0; 1024];
    let mut expected_len = None;
    loop {
        let count = stream.read(&mut buffer).unwrap();
        assert_ne!(count, 0, "server closed before returning an HTTP response");
        response.extend_from_slice(&buffer[..count]);

        if expected_len.is_none()
            && let Some(header_end) = response.windows(4).position(|window| window == b"\r\n\r\n")
        {
            let headers = std::str::from_utf8(&response[..header_end]).unwrap();
            let body_len = headers
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().unwrap())
                })
                .expect("response has a content length");
            expected_len = Some(header_end + 4 + body_len);
        }

        if let Some(expected_len) = expected_len
            && response.len() >= expected_len
        {
            response.truncate(expected_len);
            break;
        }
    }

    let response = String::from_utf8(response).unwrap();
    let (headers, body) = response.split_once("\r\n\r\n").unwrap();
    assert!(headers.starts_with("HTTP/1.1 403 "), "{headers}");
    serde_json::from_str(body).unwrap()
}

fn host_edit_audit_rows(fixture: &Fixture) -> Vec<orbit_types::telemetry::AuditEvent> {
    let audit_path = orbit_config::resolved_audit_db_path(
        &orbit_common::Env::capture(),
        &orbit_config::ConfigRoots::global_only(&fixture.global),
    )
    .unwrap();
    let audit =
        orbit_core::test_support::fixture_store::Store::open_read_only(&audit_path).unwrap();
    let mut rows = audit
        .read()
        .unwrap()
        .audit_event()
        .list(&orbit_core::test_support::fixture_store::AuditEventFilter {
            target_type: Some("host.edit".into()),
            ..Default::default()
        })
        .unwrap();
    rows.reverse();
    rows
}

#[test]
fn host_edits_are_denied_before_an_incomplete_body_is_read() {
    isolated(
        "host::host_edits_are_denied_before_an_incomplete_body_is_read",
        || {
            let fixture = Fixture::new();
            let server = fixture.server(false);

            for (method, path) in [("POST", "/api/hosts"), ("PATCH", "/api/hosts/alpha")] {
                let response = read_response_without_finishing_request_body(&server, method, path);
                assert_eq!(response["code"], "authorization_denied", "{method} {path}");
            }

            let delete_response = server
                .request("DELETE", "/api/hosts/alpha")
                .header("origin", &server.origin)
                .send()
                .unwrap();
            assert_eq!(delete_response.status().as_u16(), 403);
            let delete_body: Value = delete_response.json().unwrap();
            assert_eq!(delete_body["code"], "authorization_denied");

            let rows = host_edit_audit_rows(&fixture);
            assert_eq!(rows.len(), 3, "{rows:?}");
            for (row, (expected_op, expected_target)) in
                rows.iter()
                    .zip([("add", "unread"), ("rename", "alpha"), ("remove", "alpha")])
            {
                assert_eq!(row.command, "dashboard.operations", "{row:?}");
                assert_eq!(
                    row.status,
                    orbit_types::telemetry::AuditEventStatus::Denied,
                    "{row:?}"
                );
                assert_eq!(row.target_id.as_deref(), Some(expected_target), "{row:?}");
                assert!(
                    row.error_message
                        .as_deref()
                        .is_some_and(|message| !message.is_empty()),
                    "{row:?}"
                );
                let arguments: Value =
                    serde_json::from_str(row.arguments_json.as_deref().unwrap()).unwrap();
                assert_eq!(arguments["operation"], expected_op, "{row:?}");
            }
        },
    );
}

#[test]
fn denied_host_removals_audit_the_parsed_force_flag() {
    isolated(
        "host::denied_host_removals_audit_the_parsed_force_flag",
        || {
            for (path, force) in [
                ("/api/hosts/alpha", false),
                ("/api/hosts/alpha?force=true", true),
            ] {
                let fixture = Fixture::new();
                write_host_entry(&fixture, "alpha", "hm_alpha", "AA", 0);
                let before = std::fs::read(fixture.global.join("hosts.toml")).unwrap();
                let server = fixture.server(false);
                let response = server
                    .request("DELETE", path)
                    .header("origin", &server.origin)
                    .send()
                    .unwrap();
                assert_eq!(response.status().as_u16(), 403);
                let body: Value = response.json().unwrap();
                assert_eq!(body["code"], "authorization_denied");
                assert_eq!(
                    std::fs::read(fixture.global.join("hosts.toml")).unwrap(),
                    before
                );
                let rows = host_edit_audit_rows(&fixture);
                assert_eq!(rows.len(), 1, "{rows:?}");
                let row = &rows[0];
                assert_eq!(row.command, "dashboard.operations");
                assert_eq!(row.status, orbit_types::telemetry::AuditEventStatus::Denied);
                assert_eq!(row.target_id.as_deref(), Some("alpha"));
                let arguments: Value =
                    serde_json::from_str(row.arguments_json.as_deref().unwrap()).unwrap();
                assert_eq!(arguments, json!({"operation": "remove", "force": force}));
            }
        },
    );
}

#[test]
fn host_edit_denials_precede_a_rejected_root() {
    isolated("host::host_edit_denials_precede_a_rejected_root", || {
        let fixture = Fixture::new();
        write_host_entry(&fixture, "alpha", "hm_alpha", "AA", 0);
        let hosts_before = std::fs::read(fixture.global.join("hosts.toml")).unwrap();

        let detour = std::ffi::OsStr::new("1");
        let server = fixture.server_with_envs(false, &[("ORBIT_HTTP_GLOBAL_DETOUR", detour)]);
        for (method, path, body) in [
            ("POST", "/api/hosts", Some(json!({ "ssh": "beta.example" }))),
            ("PATCH", "/api/hosts/alpha", Some(json!({ "name": "beta" }))),
            ("DELETE", "/api/hosts/alpha?force=true", None),
        ] {
            let mut request = server
                .request(method, path)
                .header("origin", &server.origin);
            if let Some(body) = &body {
                request = request.json(body);
            }
            let response = request.send().unwrap();
            assert_eq!(response.status().as_u16(), 403, "{method} {path}");
            let body: Value = response.json().unwrap();
            assert_eq!(body["code"], "authorization_denied", "{method} {path}");
        }
        drop(server);
        assert_eq!(
            std::fs::read(fixture.global.join("hosts.toml")).unwrap(),
            hosts_before
        );
        let rows = host_edit_audit_rows(&fixture);
        assert!(rows.is_empty(), "{rows:?}");

        // An admitted session still cannot write through the rejected root.
        let operator = fixture.server_with_envs(true, &[("ORBIT_HTTP_GLOBAL_DETOUR", detour)]);
        for (method, path, body) in [
            ("POST", "/api/hosts", Some(json!({ "ssh": "beta.example" }))),
            ("PATCH", "/api/hosts/alpha", Some(json!({ "name": "beta" }))),
            ("DELETE", "/api/hosts/alpha?force=true", None),
        ] {
            let mut request = operator
                .request(method, path)
                .header("origin", &operator.origin);
            if let Some(body) = &body {
                request = request.json(body);
            }
            let response = request.send().unwrap();
            assert_eq!(response.status().as_u16(), 400, "{method} {path}");
            let body: Value = response.json().unwrap();
            assert_eq!(body["code"], "invalid_input", "{method} {path}");
        }
        drop(operator);
        assert_eq!(
            std::fs::read(fixture.global.join("hosts.toml")).unwrap(),
            hosts_before
        );
        assert!(host_edit_audit_rows(&fixture).is_empty());
    });
}

#[test]
fn host_rename_denial_audits_decoded_percent_encoded_host_before_body_is_read() {
    isolated(
        "host::host_rename_denial_audits_decoded_percent_encoded_host_before_body_is_read",
        || {
            let fixture = Fixture::new();
            let server = fixture.server(false);

            let rename_response = read_response_without_finishing_request_body(
                &server,
                "PATCH",
                "/api/hosts/%61lpha",
            );
            assert_eq!(rename_response["code"], "authorization_denied");

            let delete_response = server
                .request("DELETE", "/api/hosts/%61lpha")
                .header("origin", &server.origin)
                .send()
                .unwrap();
            assert_eq!(delete_response.status().as_u16(), 403);
            let delete_body: Value = delete_response.json().unwrap();
            assert_eq!(delete_body["code"], "authorization_denied");
            drop(server);

            write_host_entry(&fixture, "alpha", "hm_alpha", "AA", 0);
            let operator = fixture.server(true);
            let admitted_rename = operator
                .request("PATCH", "/api/hosts/%61lpha")
                .header("origin", &operator.origin)
                .json(&json!({ "name": "beta" }))
                .send()
                .unwrap();
            assert_eq!(admitted_rename.status().as_u16(), 200);
            let admitted_body: Value = admitted_rename.json().unwrap();
            assert_eq!(admitted_body["action"], "renamed");
            assert_eq!(admitted_body["previous_name"], "alpha");
            assert_eq!(admitted_body["entry"]["name"], "beta");
            drop(operator);

            let rows = host_edit_audit_rows(&fixture);
            assert_eq!(rows.len(), 3, "{rows:?}");
            for (row, (expected_op, expected_status)) in rows.iter().zip([
                ("rename", orbit_types::telemetry::AuditEventStatus::Denied),
                ("remove", orbit_types::telemetry::AuditEventStatus::Denied),
                ("rename", orbit_types::telemetry::AuditEventStatus::Success),
            ]) {
                assert_eq!(row.command, "dashboard.operations", "{row:?}");
                assert_eq!(row.status, expected_status, "{row:?}");
                assert_eq!(row.target_id.as_deref(), Some("alpha"), "{row:?}");
                let arguments: Value =
                    serde_json::from_str(row.arguments_json.as_deref().unwrap()).unwrap();
                assert_eq!(arguments["operation"], expected_op, "{row:?}");
            }
        },
    );
}

fn wait_gate(gate: &Path, point: &str) {
    let reached = gate.join(format!("{point}.reached"));
    let deadline = Instant::now() + Duration::from_secs(30);
    while !reached.exists() {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for gate {point}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn gate_file(gate: &Path, point: &str, kind: &str) {
    std::fs::write(gate.join(format!("{point}.{kind}")), b"x").unwrap();
}

#[test]
fn host_resources_are_host_scoped_and_expose_pressure_recovery_unknown_and_age() {
    isolated(
        "host::host_resources_are_host_scoped_and_expose_pressure_recovery_unknown_and_age",
        || {
            let fixture = Fixture::new();
            let server = fixture.resource_server();
            let first = json_ok(server.get("/api/host/resources?workspace=missing"));
            assert_eq!(first["cpu"]["severity"], json!("critical"));
            assert_eq!(first["throttle"], json!(false));
            assert!(first["sample_age_seconds"].as_f64().unwrap() >= 10.0);
            assert_eq!(first["disk"]["percent"], json!(92.0));
            assert_eq!(first["disk"]["severity"], json!("critical"));
            assert!(first["disk"]["path"].as_str().is_some());
            assert!(
                first.get("disks").is_none(),
                "the HTTP surface aggregates watched paths"
            );
            json_ok(server.get("/api/host/resources?workspace=all"));
            let held = json_ok(server.get("/api/host/resources"));
            assert_eq!(held["throttle"], json!(true));
            assert_eq!(held["disk"]["percent"], json!(92.0));
            assert_eq!(
                held["pressures"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|pressure| pressure["resource"].as_str().unwrap().starts_with("disk "))
                    .count(),
                1
            );
            assert!(!held["reason"].as_str().unwrap().is_empty());
            let unknown = json_ok(server.get("/api/host/resources"));
            assert_eq!(unknown["cpu"]["percent"], json!(null));
            assert_eq!(unknown["cpu"]["severity"], json!("unknown"));
            assert_eq!(unknown["throttle"], json!(false));
            assert_eq!(unknown["disk"], json!(null));
            let stale = json_ok(server.get("/api/host/resources"));
            assert_eq!(stale["stale"], json!(true));
            assert_eq!(stale["disk"], json!(null));
            assert_eq!(stale["memory"]["severity"], json!("unknown"));
            let asset = server.get("/static/js/host-resources.js");
            assert!(asset.status().is_success());
            assert!(
                asset.headers()["content-type"]
                    .to_str()
                    .unwrap()
                    .starts_with("application/javascript")
            );
        },
    );
}

#[test]
fn hosts_list_never_pairs_repaired_snapshot_with_older_load_error() {
    isolated(
        "host::hosts_list_never_pairs_repaired_snapshot_with_older_load_error",
        || {
            let fixture = Fixture::new();
            let gate = fixture.path("host-gate");
            std::fs::create_dir_all(&gate).unwrap();
            write_host_entry(&fixture, "alpha", "hm_alpha", "AA", 0);
            let server = fixture.server_with_envs(
                false,
                &[("ORBIT_TEST_HOSTS_PUBLISH_GATE", gate.as_os_str())],
            );
            let origin = server.origin.clone();

            let v1 = get_hosts(&origin);
            let generation_v1 = v1["generation"].as_u64().unwrap();
            assert!(host_names(&v1).contains(&"alpha"), "{v1}");
            assert_eq!(v1["load_error"], json!(null), "{v1}");

            // Failure-to-repair overlap: request A records the malformed
            // file's error and pauses before reading the published view;
            // request B repairs the file and pauses between publishing the
            // repaired snapshot and clearing the older error.
            for point in [
                "pin-after-reload",
                "publish-before-clear",
                "pin-read-attempted",
            ] {
                gate_file(&gate, point, "armed");
            }
            std::fs::write(
                fixture.global.join("hosts.toml"),
                "schema_version = \"broken\"\n[[hosts]]\nname = [\n",
            )
            .unwrap();
            let origin_a = origin.clone();
            let request_a = std::thread::spawn(move || get_hosts(&origin_a));
            wait_gate(&gate, "pin-after-reload");

            write_host_entry(&fixture, "beta", "hm_beta", "BB", 24);
            let origin_b = origin.clone();
            let request_b = std::thread::spawn(move || get_hosts(&origin_b));
            wait_gate(&gate, "publish-before-clear");

            gate_file(&gate, "pin-after-reload", "release");
            wait_gate(&gate, "pin-read-attempted");
            gate_file(&gate, "publish-before-clear", "release");

            let a = request_a.join().unwrap();
            let b = request_b.join().unwrap();
            let generation_v2 = b["generation"].as_u64().unwrap();
            assert!(generation_v2 > generation_v1, "v1={v1} b={b}");
            for body in [&a, &b] {
                assert_eq!(
                    body["generation"].as_u64().unwrap(),
                    generation_v2,
                    "{body}"
                );
                assert!(host_names(body).contains(&"beta"), "{body}");
                assert!(!host_names(body).contains(&"alpha"), "{body}");
                assert_eq!(
                    body["load_error"],
                    json!(null),
                    "repaired generation must not carry the older load error: {body}"
                );
            }

            // A malformed newer file reports its error beside the last valid
            // snapshot and is retried on the next request.
            std::fs::write(
                fixture.global.join("hosts.toml"),
                "schema_version = \"broken-again\"\n[[hosts]]\nname = [ [\n# retry\n",
            )
            .unwrap();
            for _ in 0..2 {
                let failed = get_hosts(&origin);
                assert_eq!(
                    failed["generation"].as_u64().unwrap(),
                    generation_v2,
                    "{failed}"
                );
                assert!(host_names(&failed).contains(&"beta"), "{failed}");
                assert!(failed["load_error"]["message"].is_string(), "{failed}");
            }

            // Repair clears the error; an unchanged file keeps its generation.
            write_host_entry(&fixture, "gamma", "hm_gamma", "GA", 48);
            let repaired = get_hosts(&origin);
            let generation_v3 = repaired["generation"].as_u64().unwrap();
            assert!(generation_v3 > generation_v2, "{repaired}");
            assert!(host_names(&repaired).contains(&"gamma"), "{repaired}");
            assert_eq!(repaired["load_error"], json!(null), "{repaired}");
            let unchanged = get_hosts(&origin);
            assert_eq!(
                unchanged["generation"].as_u64().unwrap(),
                generation_v3,
                "{unchanged}"
            );
            assert!(host_names(&unchanged).contains(&"gamma"), "{unchanged}");
            assert_eq!(unchanged["load_error"], json!(null), "{unchanged}");

            // Removing a retired file returns every file to the identity of
            // the last valid load, which still has to clear the error.
            let retired = fixture.global.join("mcp-destinations.toml");
            std::fs::write(&retired, "schema_version = 1\n").unwrap();
            let conflicted = get_hosts(&origin);
            assert_eq!(
                conflicted["load_error"]["code"],
                json!("host_file_conflict"),
                "{conflicted}"
            );
            assert_eq!(
                conflicted["generation"].as_u64().unwrap(),
                generation_v3,
                "{conflicted}"
            );
            std::fs::remove_file(&retired).unwrap();
            let restored = get_hosts(&origin);
            assert_eq!(restored["load_error"], json!(null), "{restored}");
            assert!(host_names(&restored).contains(&"gamma"), "{restored}");
            let unchanged = get_hosts(&origin);
            assert_eq!(unchanged["generation"], restored["generation"]);
        },
    );
}

#[test]
fn global_host_resources_work_without_a_selected_workspace_and_use_global_settings() {
    isolated(
        "host::global_host_resources_work_without_a_selected_workspace_and_use_global_settings",
        || {
            let fixture = Fixture::new();
            std::fs::write(fixture.global.join("config.toml"), "[workflow.resource_throttle]\nenabled = false\ndisk_high_percent = 95\ndisk_resume_percent = 90").unwrap();
            let server = fixture.server(false);
            let sample = json_ok(server.get("/api/host/resources?workspace=missing"));
            assert_eq!(sample["thresholds"]["enabled"], json!(false));
            assert_eq!(sample["thresholds"]["disk_high_percent"], json!(95));
            assert_eq!(sample["throttle"], json!(false));
            assert!(sample.get("disks").is_none());
            assert!(sample["disk"]["percent"].as_f64().is_some());
            let path = sample["disk"]["path"].as_str().unwrap();
            assert!(
                [
                    fixture.global.clone(),
                    fixture.work.parent().unwrap().to_path_buf(),
                    fixture.work.join("state/worktrees"),
                ]
                .iter()
                .any(|watched| watched == std::path::Path::new(path)),
                "the aggregate must name a watched path; ties on one filesystem may select any of them"
            );
        },
    );
}

/// The relative module specifiers `source` imports, statically or dynamically.
fn relative_imports(source: &str) -> Vec<&str> {
    let mut specs = Vec::new();
    for opener in ["from '", "from \"", "import('", "import(\""] {
        let quote = opener.chars().last().unwrap();
        for (at, _) in source.match_indices(opener) {
            let rest = &source[at + opener.len()..];
            let Some(end) = rest.find(quote) else {
                continue;
            };
            let spec = &rest[..end];
            if spec.starts_with("./") || spec.starts_with("../") {
                specs.push(spec);
            }
        }
    }
    specs
}

/// `spec` resolved against the module served at `base`.
fn resolve_module(base: &str, spec: &str) -> String {
    let mut parts: Vec<&str> = base.split('/').collect();
    parts.pop();
    for segment in spec.split('/') {
        match segment {
            "." => {}
            ".." => {
                parts.pop();
            }
            name => parts.push(name),
        }
    }
    parts.join("/")
}

/// Dashboard assets are served from the embedded file table, so a module left
/// out of it breaks the page `orbit web serve` sends even when the checkout
/// still has the file. Every module the page's import graph reaches is served.
#[test]
fn every_module_the_dashboard_imports_is_served() {
    isolated("host::every_module_the_dashboard_imports_is_served", || {
        let fixture = Fixture::new();
        let server = fixture.server(false);
        let mut pending = vec!["/static/app.js".to_string()];
        let mut served = std::collections::BTreeSet::new();
        while let Some(path) = pending.pop() {
            if !served.insert(path.clone()) {
                continue;
            }
            let response = server.get(&path);
            assert!(
                response.status().is_success(),
                "{path} is imported by the dashboard but not served: {}",
                response.status()
            );
            let source = response.text().unwrap();
            pending.extend(
                relative_imports(&source)
                    .into_iter()
                    .map(|spec| resolve_module(&path, spec)),
            );
        }
        assert!(
            served.contains("/static/js/drain-start.js"),
            "the walk reaches the Drain start composer: {served:?}"
        );
    });
}

#[test]
fn hosts_reuse_workspace_projection_and_observe_registry_replacements() {
    isolated(
        "host::hosts_reuse_workspace_projection_and_observe_registry_replacements",
        || {
            use orbit_registry::workspace_registry::{
                load_registry_from_read_only, save_registry_to,
            };
            let fixture = Fixture::new();
            let path = fixture.global.join("workspaces.json");
            let mut registry = load_registry_from_read_only(&path).unwrap().registry;
            for index in 1..13 {
                let id = format!("ws_projection_{index:02}");
                let repo = fixture.path(&format!("repo-{index}"));
                let orbit = repo.join(".orbit");
                std::fs::create_dir_all(&orbit).unwrap();
                std::fs::write(
                    orbit.join("config.yaml"),
                    format!("schema_version: 1\nworkspace_id: {id}\n"),
                )
                .unwrap();
                let mut workspace = registry.workspaces[0].clone();
                workspace.id = id.clone();
                workspace.name = format!("projection-{index:02}");
                registry.workspaces.push(workspace);
                registry
                    .checkouts
                    .push(orbit_types::workspace::WorkspaceCheckout::owner(
                        id, repo, orbit,
                    ));
            }
            save_registry_to(&registry, &path).unwrap();
            write_host_entry(&fixture, "remote", "hm_0000000000000099", "RR", 0);
            let trace = fixture.path("projection.jsonl");
            let env = vec![("ORBIT_HTTP_HOST_PROJECTION_TRACE", trace.as_os_str())];
            #[cfg(unix)]
            let (ssh_log, search_path) = {
                use std::os::unix::fs::PermissionsExt;
                let bin = fixture.path("probe-bin");
                std::fs::create_dir_all(&bin).unwrap();
                let script = bin.join("ssh");
                std::fs::write(
                    &script,
                    r#"#!/bin/sh
printf 'probe\n' >> "$HOST_PROJECTION_SSH_LOG"
exit 99
"#,
                )
                .unwrap();
                std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
                let log = fixture.path("ssh-calls.log");
                let mut paths = vec![bin];
                paths.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap()));
                (log, std::env::join_paths(paths).unwrap())
            };
            #[cfg(unix)]
            let env = {
                let mut env = env;
                env.extend([
                    ("PATH", search_path.as_os_str()),
                    ("HOST_PROJECTION_SSH_LOG", ssh_log.as_os_str()),
                ]);
                env
            };
            let server = fixture.server_with_envs(false, &env);
            let first = get_hosts(&server.origin);
            assert_eq!(
                first["hosts"][0]["workspaces"].as_array().unwrap().len(),
                13
            );
            assert_eq!(first["hosts"][1]["reachable"], json!(null));
            assert_eq!(first["hosts"][1]["error"], json!(null));
            for _ in 0..20 {
                assert_eq!(get_hosts(&server.origin), first);
            }
            let parses = || std::fs::read_to_string(&trace).unwrap().lines().count();
            assert_eq!(
                parses(),
                1,
                "unchanged host-list reads must reuse registry parse/validation"
            );

            // save_registry_to replaces the file atomically. Equal-length names
            // exercise content invalidation without relying on clock granularity.
            registry.workspaces[1].name = "replacement01".into();
            save_registry_to(&registry, &path).unwrap();
            let replaced = get_hosts(&server.origin);
            assert_eq!(
                replaced["hosts"][0]["workspaces"][1]["name"],
                json!("replacement01")
            );
            assert_eq!(parses(), 2);
            assert_eq!(get_hosts(&server.origin)["hosts"], replaced["hosts"]);
            assert_eq!(parses(), 2);

            let replacement = fixture.path("replacement.json");
            std::fs::write(&replacement, "{broken").unwrap();
            std::fs::rename(&replacement, &path).unwrap();
            let malformed = get_hosts(&server.origin);
            assert_eq!(malformed["hosts"][0]["workspaces"], json!([]));
            // An unreadable catalog is reported, never passed off as an empty one.
            assert_eq!(
                malformed["hosts"][0]["error"]["code"],
                json!("workspace_catalog_unreadable")
            );
            assert!(
                malformed["hosts"][0]["error"]["message"]
                    .as_str()
                    .unwrap()
                    .contains("malformed"),
                "malformed bytes are diagnosed as a malformed document"
            );
            assert_eq!(malformed["hosts"][1], first["hosts"][1]);
            assert_eq!(get_hosts(&server.origin), malformed);
            assert_eq!(
                parses(),
                3,
                "malformed unchanged bytes also reuse their empty projection"
            );
            save_registry_to(&registry, &path).unwrap();
            assert_eq!(get_hosts(&server.origin)["hosts"], replaced["hosts"]);

            // A well-formed catalog from a newer build stays unreadable and says
            // so, rather than being reported as malformed.
            let mut newer: Value =
                serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
            newer["schema_version"] =
                json!(u64::from(orbit_types::workspace::WORKSPACE_REGISTRY_SCHEMA_VERSION) + 1);
            std::fs::write(&path, serde_json::to_string(&newer).unwrap()).unwrap();
            let ahead = get_hosts(&server.origin);
            assert_eq!(ahead["hosts"][0]["workspaces"], json!([]));
            assert_eq!(
                ahead["hosts"][0]["error"]["code"],
                json!("workspace_catalog_unreadable")
            );
            let ahead_message = ahead["hosts"][0]["error"]["message"].as_str().unwrap();
            assert!(
                ahead_message.contains("newer") && ahead_message.contains("Upgrade Orbit"),
                "{ahead_message}"
            );
            assert!(!ahead_message.contains("malformed"), "{ahead_message}");
            save_registry_to(&registry, &path).unwrap();
            assert_eq!(get_hosts(&server.origin)["hosts"], replaced["hosts"]);

            // Missing files and invalid machine context must not serve stale
            // rows. Both recover immediately after repair.
            std::fs::rename(&path, &replacement).unwrap();
            let missing = get_hosts(&server.origin);
            assert_eq!(missing["hosts"][0]["workspaces"], json!([]));
            // A catalog that does not exist is an empty one, not a read failure.
            assert_eq!(missing["hosts"][0]["error"], Value::Null);
            std::fs::rename(&replacement, &path).unwrap();
            assert_eq!(get_hosts(&server.origin)["hosts"], replaced["hosts"]);
            let config = fixture.global.join("config.toml");
            let valid = std::fs::read_to_string(&config).unwrap();
            let original_machine = fixture.machine_id();
            std::fs::write(&config, "[machine]\nid = 123\n").unwrap();
            let bad_identity = get_hosts(&server.origin);
            assert_eq!(bad_identity["hosts"][0]["workspaces"], json!([]));
            assert_eq!(
                bad_identity["hosts"][0]["error"]["code"],
                json!("workspace_catalog_unreadable")
            );
            std::fs::write(
                &config,
                valid.replace(&original_machine, "hm_0000000000000088"),
            )
            .unwrap();
            let other_machine = get_hosts(&server.origin);
            assert_eq!(other_machine["hosts"][0]["workspaces"], json!([]));
            assert_eq!(
                other_machine["hosts"][0]["error"]["code"],
                json!("workspace_catalog_unreadable")
            );
            std::fs::write(&config, valid).unwrap();
            assert_eq!(get_hosts(&server.origin)["hosts"], replaced["hosts"]);
            #[cfg(unix)]
            {
                std::fs::rename(&path, &replacement).unwrap();
                std::os::unix::fs::symlink(&replacement, &path).unwrap();
                let linked = get_hosts(&server.origin);
                assert_eq!(linked["hosts"][0]["workspaces"], json!([]));
                assert_eq!(
                    linked["hosts"][0]["error"]["code"],
                    json!("workspace_catalog_unreadable")
                );
                std::fs::remove_file(&path).unwrap();
                std::fs::rename(&replacement, &path).unwrap();
                assert_eq!(get_hosts(&server.origin)["hosts"], replaced["hosts"]);
            }
            #[cfg(unix)]
            assert!(
                !ssh_log.exists(),
                "cached host reads must launch zero SSH probes"
            );
        },
    );
}

#[test]
fn hosts_diagnose_truncation_even_after_an_earlier_schema_type_error() {
    isolated(
        "host::hosts_diagnose_truncation_even_after_an_earlier_schema_type_error",
        || {
            let fixture = Fixture::new();
            let path = fixture.global.join("workspaces.json");
            // The server refuses to start on a malformed catalog, so the bad
            // bytes arrive after startup, as a replacement the reads observe.
            let server = fixture.server_with_envs(false, &[]);

            // `schema_version` has the wrong type before the document is cut
            // off. A typed probe that stops at the type error must not read
            // this as a validation failure.
            std::fs::write(&path, r#"{"schema_version":"1""#).unwrap();
            let truncated = get_hosts(&server.origin);
            assert_eq!(truncated["hosts"][0]["workspaces"], json!([]));
            assert_eq!(
                truncated["hosts"][0]["error"]["code"],
                json!("workspace_catalog_unreadable")
            );
            let truncated_message = truncated["hosts"][0]["error"]["message"].as_str().unwrap();
            assert!(
                truncated_message.contains("malformed"),
                "{truncated_message}"
            );
            assert!(
                !truncated_message.contains("schema_version"),
                "the diagnostic must not echo catalog contents: {truncated_message}"
            );

            // The well-formed control has the same wrong-typed field and keeps
            // the generic validation diagnosis.
            std::fs::write(&path, r#"{"schema_version":"1"}"#).unwrap();
            let control = get_hosts(&server.origin);
            assert_eq!(control["hosts"][0]["workspaces"], json!([]));
            assert_eq!(
                control["hosts"][0]["error"]["code"],
                json!("workspace_catalog_unreadable")
            );
            let control_message = control["hosts"][0]["error"]["message"].as_str().unwrap();
            assert!(
                control_message.contains("not a valid workspace catalog"),
                "{control_message}"
            );
            assert!(!control_message.contains("malformed"), "{control_message}");
            assert!(
                !control_message.contains("schema_version"),
                "the diagnostic must not echo catalog contents: {control_message}"
            );
        },
    );
}
