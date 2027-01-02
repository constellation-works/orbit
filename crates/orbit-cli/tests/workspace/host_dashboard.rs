//! [ORB-14451] Settings › Hosts' HTTP API, served by `orbit web serve` for a
//! local install whose remote hosts are real Orbit installations reached
//! through the fleet's fake `ssh` (see `host_fleet`).
//!
//! The dashboard and `orbit host … --json` agree on shared row fields, typed
//! refusals, and `hosts.toml` bytes. The operator dashboard also advertises a
//! local Unix socket, and takes writes only from a browser enrolled with a
//! ticket from `orbit web open`.

use reqwest::blocking::{Client, RequestBuilder, Response};
use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader};
use std::os::unix::fs::FileTypeExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use crate::child_guard::ChildGuard;
use crate::git_repo;
use crate::host_fleet::{Fleet, host_row};

const PRESS_TOKEN_HEADER: &str = "x-orbit-press-token";

pub(crate) struct Dashboard {
    _server: ChildGuard,
    client: Client,
    origin: String,
    /// The press token this client enrolled with.
    press_token: Option<String>,
}

impl Dashboard {
    /// Host-file edits are governed, so the operator's dashboard is served
    /// with `--operator`; without it the session has agent capability only.
    pub(crate) fn start(fleet: &Fleet, operator: bool) -> Self {
        Self::serve(
            &|args| fleet.process(&fleet.local.home, &fleet.local_repo, args),
            operator,
        )
    }

    /// Serve the dashboard of any host; `orbit` builds one command there.
    pub(crate) fn serve(orbit: &dyn Fn(&[&str]) -> Command, operator: bool) -> Self {
        let mut args = vec!["web", "serve", "--port", "0", "--no-open"];
        if operator {
            args.push("--operator");
        }
        let mut server = ChildGuard::new(
            orbit(&args)
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .expect("spawn orbit web serve"),
        );
        let mut stdout = BufReader::new(server.stdout.take().expect("piped stdout"));
        let mut announcement = String::new();
        stdout
            .read_line(&mut announcement)
            .expect("read the dashboard announcement");
        // Keep draining so a chatty server never blocks on a full pipe.
        std::thread::spawn(move || {
            let _ = std::io::copy(&mut stdout, &mut std::io::sink());
        });
        let authority = announcement
            .trim()
            .strip_prefix("Dashboard listening on http://")
            .unwrap_or_else(|| panic!("dashboard announcement: {announcement:?}"))
            .to_string();
        let mut dashboard = Self {
            _server: server,
            client: Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(90))
                .build()
                .expect("HTTP client"),
            origin: format!("http://{authority}"),
            press_token: None,
        };
        dashboard.press_token = Some(dashboard.enrol(orbit, &authority));
        dashboard
    }

    pub(crate) fn get(&self, path: &str) -> (u16, Value) {
        reply(self.request("GET", path).send().expect("GET"))
    }

    /// A mutation from the dashboard's own page: Origin matches the server.
    pub(crate) fn send(&self, method: &str, path: &str, body: Option<Value>) -> (u16, Value) {
        let mut request = self.request(method, path).header("origin", &self.origin);
        if let Some(token) = &self.press_token {
            request = request.header(PRESS_TOKEN_HEADER, token);
        }
        if let Some(body) = body {
            request = request.json(&body);
        }
        reply(request.send().expect("mutation"))
    }

    /// Enrol this client as the operator's browser: a ticket from
    /// `orbit web open --no-open`, traded at `POST /api/session`.
    fn enrol(&self, orbit: &dyn Fn(&[&str]) -> Command, authority: &str) -> String {
        let port = authority.rsplit_once(':').expect("a port").1;
        let output = orbit(&["web", "open", "--no-open", "--port", port])
            .stderr(Stdio::null())
            .output()
            .expect("run orbit web open");
        assert!(output.status.success(), "orbit web open: {output:?}");
        let url = String::from_utf8(output.stdout).expect("UTF-8 ticket URL");
        let ticket = url
            .trim()
            .split_once("#press-ticket=")
            .unwrap_or_else(|| panic!("a ticket URL: {url:?}"))
            .1;
        let (status, body) = reply(
            self.request("POST", "/api/session")
                .header("origin", &self.origin)
                .json(&json!({ "ticket": ticket }))
                .send()
                .expect("trade the ticket"),
        );
        assert_eq!(status, 200, "ticket trade: {body}");
        body["token"].as_str().expect("a press token").to_string()
    }

    fn request(&self, method: &str, path: &str) -> RequestBuilder {
        self.client.request(
            method.parse().expect("HTTP method"),
            format!("{}{path}", self.origin),
        )
    }
}

pub(crate) fn reply(response: Response) -> (u16, Value) {
    let status = response.status().as_u16();
    let text = response.text().expect("response body");
    let body = serde_json::from_str(&text).unwrap_or_else(|_| json!({ "raw": text }));
    (status, body)
}

pub(crate) fn ok(status_and_body: (u16, Value)) -> Value {
    let (status, body) = status_and_body;
    assert!((200..300).contains(&status), "HTTP {status}: {body}");
    body
}

pub(crate) fn refused(status_and_body: (u16, Value), status: u16, code: &str) -> Value {
    let (actual, body) = status_and_body;
    assert_eq!(actual, status, "{body}");
    assert_eq!(body["code"], code, "{body}");
    assert!(
        body["error"]
            .as_str()
            .is_some_and(|message| !message.is_empty()),
        "a refusal names what to do: {body}"
    );
    body
}

/// SSH targets the fake `ssh` was asked to reach, in order.
fn ssh_calls(fleet: &Fleet) -> usize {
    fs::read_to_string(fleet.routes.with_extension("calls"))
        .map(|calls| calls.lines().count())
        .unwrap_or(0)
}

fn assert_operator_host_list_matches_cli(dashboard: &Value, cli: &Value) {
    let mut hosts = dashboard["hosts"].clone();
    let local = hosts[0].as_object_mut().expect("local dashboard host row");
    assert_eq!(local["local"], true, "the local host first");
    let socket = local
        .remove("write_socket")
        .expect("the operator dashboard advertises a local write socket");
    let path = Path::new(socket.as_str().expect("write_socket is a path string"));
    assert!(path.is_absolute(), "write_socket is absolute: {path:?}");
    let metadata = fs::symlink_metadata(path).expect("advertised write socket exists");
    assert!(
        metadata.file_type().is_socket(),
        "the advertised endpoint is a Unix socket: {path:?}"
    );
    assert_eq!(hosts, cli["hosts"], "same shared host rows as the CLI");
}

#[test]
fn dashboard_host_api_runs_the_cli_operations_with_its_shape_errors_and_bytes() {
    let fleet = Fleet::new();
    if !fleet.has_forward_socket() {
        return;
    }
    let alpha = fleet.install("alpha", "alpha", "AL");
    let beta = fleet.install("beta", "beta", "BE");
    fleet.route("alpha", &alpha, "plain");
    fleet.route("alpha-again", &alpha, "plain");
    fleet.route("beta", &beta, "plain");
    fleet.route("myself", &fleet.local, "plain");
    let dashboard = Dashboard::start(&fleet, true);

    // Mutations need the dashboard's own loopback Origin; a refused request
    // never reaches the operation, so nothing is probed or written.
    let calls = ssh_calls(&fleet);
    for request in [
        dashboard
            .request("POST", "/api/hosts")
            .json(&json!({ "ssh": "alpha" })),
        dashboard
            .request("POST", "/api/hosts")
            .header("origin", "http://evil.example")
            .json(&json!({ "ssh": "alpha" })),
        dashboard
            .request("DELETE", "/api/hosts/alpha")
            .header("origin", "http://localhost:1"),
    ] {
        let (status, body) = reply(request.send().expect("cross-origin request"));
        assert_eq!(status, 403, "the origin guard refuses it: {body}");
    }
    assert_eq!(
        ssh_calls(&fleet),
        calls,
        "a refused origin opens no session"
    );
    assert!(fleet.hosts_bytes().is_none(), "and writes nothing");

    // A session without the operator capability lists hosts read-only, and
    // its edits are refused before the operation runs.
    let agent = Dashboard::start(&fleet, false);
    let listing = ok(agent.get("/api/hosts?probe=false"));
    assert_eq!(listing["host_edit"]["authorized"], false, "{listing}");
    assert_eq!(
        listing["hosts"],
        fleet.json(&["host", "list", "--no-probe", "--json"])["hosts"],
        "the read-only dashboard publishes the same host rows as the CLI"
    );
    for (method, path, body) in [
        ("POST", "/api/hosts", Some(json!({ "ssh": "alpha" }))),
        (
            "PATCH",
            "/api/hosts/alpha",
            Some(json!({ "name": "renamed" })),
        ),
        ("DELETE", "/api/hosts/alpha?force=true", None),
    ] {
        refused(agent.send(method, path, body), 403, "authorization_denied");
    }
    drop(agent);
    assert_eq!(ssh_calls(&fleet), calls, "a denied edit opens no session");
    assert!(fleet.hosts_bytes().is_none(), "and writes nothing");
    let listing = ok(dashboard.get("/api/hosts?probe=false"));
    assert_eq!(listing["host_edit"]["authorized"], true, "{listing}");
    let denied_rows = host_edit_rows(&fleet);
    assert_eq!(
        denied_rows.len(),
        3,
        "each denied edit records a dashboard.operations row: {denied_rows:?}"
    );
    for (row, (operation, target)) in
        denied_rows
            .iter()
            .zip([("add", "unread"), ("rename", "alpha"), ("remove", "alpha")])
    {
        assert_eq!(row["command"], "dashboard.operations", "{row}");
        assert_eq!(row["status"], "denied", "{row}");
        assert_eq!(row["target_id"], target, "{row}");
        assert!(
            row["error_message"]
                .as_str()
                .is_some_and(|message| !message.is_empty()),
            "{row}"
        );
        let arguments: Value =
            serde_json::from_str(row["arguments_json"].as_str().unwrap()).unwrap();
        assert_eq!(arguments["operation"], operation, "{row}");
    }
    let denied_count = denied_rows.len();

    // The ssh value is an SSH destination and nothing else, refused before
    // any process starts; the body takes no command or extra fields.
    for body in [
        json!({ "ssh": "-oProxyCommand=evil" }),
        json!({ "ssh": "alpha beta" }),
        json!({ "ssh": "alpha\tbeta" }),
        json!({ "ssh": "alpha;touch pwned" }),
        json!({ "ssh": "$(id)" }),
        json!({ "ssh": "alpha|cat" }),
        json!({ "ssh": "" }),
    ] {
        refused(
            dashboard.send("POST", "/api/hosts", Some(body)),
            400,
            "invalid_input",
        );
    }
    let edit_rows = host_edit_rows(&fleet);
    assert_eq!(
        edit_rows.len() - denied_count,
        7,
        "each invalid SSH edit is audited"
    );
    assert!(
        edit_rows[denied_count..]
            .iter()
            .all(|row| row["status"] == "failure")
    );
    for body in [
        json!({ "ssh": "alpha", "command": "orbit mcp serve" }),
        json!({ "ssh": "alpha", "options": ["-oProxyCommand=evil"] }),
        json!({ "name": "alpha" }),
    ] {
        refused(
            dashboard.send("POST", "/api/hosts", Some(body)),
            400,
            "invalid_input",
        );
    }
    assert_eq!(
        host_edit_rows(&fleet),
        edit_rows,
        "authorized requests rejected while parsing leave no host-edit row"
    );
    assert_eq!(ssh_calls(&fleet), calls, "no ssh process was started");
    assert!(fleet.hosts_bytes().is_none());

    // Add: the CLI's change report, and the file the CLI writes.
    let added = ok(dashboard.send("POST", "/api/hosts", Some(json!({ "ssh": "alpha" }))));
    assert_eq!(added["action"], "added", "{added}");
    let rows = host_edit_rows(&fleet);
    assert_eq!(rows.len(), edit_rows.len() + 1);
    assert_eq!(rows.last().expect("add audit row")["status"], "success");
    assert_eq!(
        added["entry"],
        json!({ "name": "alpha", "machine_id": alpha.machine_id, "ssh": "alpha", "task_prefix": "AL" }),
        "{added}"
    );
    assert_eq!(added["host"]["reachable"], true, "{added}");
    let dashboard_bytes = fleet.hosts_bytes();
    fleet.json(&["host", "remove", "alpha", "--json"]);
    fleet.json(&["host", "add", "alpha", "--json"]);
    assert_eq!(
        fleet.hosts_bytes(),
        dashboard_bytes,
        "the dashboard leaves hosts.toml byte-identical to the CLI"
    );

    let before = fleet.hosts_bytes();
    for (body, status, code) in [
        (json!({ "ssh": "alpha-again" }), 409, "host_exists"),
        (
            json!({ "ssh": "beta", "name": "ALPHA" }),
            409,
            "host_name_conflict",
        ),
        (
            json!({ "ssh": "beta", "name": " ALPHA " }),
            409,
            "host_name_conflict",
        ),
        (json!({ "ssh": "beta", "name": "" }), 400, "invalid_input"),
        (
            json!({ "ssh": "beta", "name": "   " }),
            400,
            "invalid_input",
        ),
        (json!({ "ssh": "myself" }), 409, "host_is_local"),
        (json!({ "ssh": "nowhere" }), 502, "unreachable_destination"),
    ] {
        let ssh = body["ssh"].as_str().expect("ssh");
        let mut args = vec!["host", "add", ssh];
        if let Some(name) = body["name"].as_str() {
            args.extend(["--name", name]);
        }
        let (cli_code, _) = fleet.refused(&args);
        assert_eq!(cli_code, code, "the CLI refuses {body} the same way");
        refused(
            dashboard.send("POST", "/api/hosts", Some(body.clone())),
            status,
            code,
        );
        assert_eq!(fleet.hosts_bytes(), before, "{body} leaves the file intact");
    }
    let (null_status, added_null) = dashboard.send(
        "POST",
        "/api/hosts",
        Some(json!({ "ssh": "beta", "name": null })),
    );
    assert_eq!(null_status, 201, "{added_null}");
    assert_eq!(added_null["entry"]["name"], "beta", "{added_null}");
    ok(dashboard.send("DELETE", "/api/hosts/beta", None));
    let added_beta = ok(dashboard.send(
        "POST",
        "/api/hosts",
        Some(json!({ "ssh": "beta", "name": " build-box " })),
    ));
    assert_eq!(added_beta["entry"]["name"], "build-box", "{added_beta}");

    // List and show: the rows `orbit host list|show --json` prints.
    let listed = ok(dashboard.get("/api/hosts"));
    let cli = fleet.json(&["host", "list", "--json"]);
    assert_operator_host_list_matches_cli(&listed, &cli);
    assert_eq!(listed["host_file"], cli["host_file"]);
    assert_eq!(listed["legacy"], cli["legacy"]);
    assert!(listed["load_error"].is_null(), "{listed}");
    assert_eq!(host_row(&listed, "alpha")["workspaces"][0]["role"], "owner");

    fleet.unroute("beta");
    let listed = ok(dashboard.get("/api/hosts"));
    let beta_row = host_row(&listed, "build-box");
    assert_eq!(beta_row["reachable"], false, "{beta_row}");
    assert_eq!(beta_row["error"]["code"], "unreachable_destination");
    assert_eq!(
        beta_row["machine_id"],
        beta.machine_id.as_str(),
        "an unreachable host keeps its cached row"
    );
    fleet.route("beta", &beta, "plain");

    let calls = ssh_calls(&fleet);
    let cached = ok(dashboard.get("/api/hosts?probe=false"));
    assert_eq!(ssh_calls(&fleet), calls, "probe=false opens no session");
    let cli = fleet.json(&["host", "list", "--no-probe", "--json"]);
    assert_operator_host_list_matches_cli(&cached, &cli);
    assert!(host_row(&cached, "alpha")["reachable"].is_null());

    let shown = ok(dashboard.get("/api/hosts/ALPHA"));
    assert_eq!(shown, fleet.json(&["host", "show", "alpha", "--json"]));
    assert_eq!(
        shown["dependents"],
        json!({ "replica_checkouts": [], "pull_drains": [] })
    );
    refused(dashboard.get("/api/hosts/alp"), 404, "unknown_host");

    // Rename.
    let renamed = ok(dashboard.send(
        "PATCH",
        "/api/hosts/alpha",
        Some(json!({ "name": "primary" })),
    ));
    assert_eq!(renamed["action"], "renamed", "{renamed}");
    assert_eq!(renamed["previous_name"], "alpha");
    assert_eq!(renamed["entry"]["name"], "primary");
    let before = fleet.hosts_bytes();
    refused(
        dashboard.send(
            "PATCH",
            "/api/hosts/primary",
            Some(json!({ "name": "BUILD-BOX" })),
        ),
        409,
        "host_name_conflict",
    );
    refused(
        dashboard.send(
            "PATCH",
            "/api/hosts/local-box",
            Some(json!({ "name": "other" })),
        ),
        409,
        "host_is_local",
    );
    assert_eq!(fleet.hosts_bytes(), before);

    // Remove: refused while a replica checkout routes to the host, with its
    // dependents; forced, it reports what lost its route.
    let replica = fleet.temp.path().join("replica-of-primary");
    git_repo::init(&replica);
    fleet.orbit_ok(
        &replica,
        &[
            "workspace",
            "init",
            "--name",
            "primary-replica",
            "--role",
            "replica",
            "--owner",
            &alpha.machine_id,
        ],
    );
    let shown = ok(dashboard.get("/api/hosts/primary"));
    assert_eq!(
        shown["dependents"]["replica_checkouts"][0]["workspace_name"], "primary-replica",
        "{shown}"
    );
    let in_use = refused(
        dashboard.send("DELETE", "/api/hosts/primary", None),
        409,
        "host_in_use",
    );
    assert_eq!(
        in_use["dependents"]["replica_checkouts"][0]["workspace_name"], "primary-replica",
        "the refusal lists its dependents: {in_use}"
    );
    let (cli_code, cli_message) = fleet.refused(&["host", "remove", "primary"]);
    assert_eq!(cli_code, "host_in_use");
    assert_eq!(
        in_use["error"],
        cli_message.as_str(),
        "the CLI's own message"
    );
    assert_eq!(fleet.hosts_bytes(), before);
    let removed = ok(dashboard.send("DELETE", "/api/hosts/primary?force=true", None));
    assert_eq!(removed["action"], "removed", "{removed}");
    assert_eq!(
        removed["orphaned"]["replica_checkouts"][0]["workspace_name"],
        "primary-replica"
    );
    refused(
        dashboard.send("DELETE", "/api/hosts/local-box", None),
        409,
        "host_is_local",
    );
    let names: Vec<_> = ok(dashboard.get("/api/hosts?probe=false"))["hosts"]
        .as_array()
        .expect("hosts")
        .iter()
        .map(|row| row["name"].clone())
        .collect();
    assert_eq!(names, vec![json!("local-box"), json!("build-box")]);

    // Every edit that reached the host file left one row, oldest first: its
    // operation, the host, how it ended and the dashboard session.
    let all_rows = host_edit_rows(&fleet);
    let rows = &all_rows[denied_count..];
    let row = |operation: &str, target: &str, force: Option<bool>| -> &Value {
        let matching: Vec<_> = rows
            .iter()
            .filter(|row| {
                let arguments: Value =
                    serde_json::from_str(row["arguments_json"].as_str().unwrap_or("null"))
                        .unwrap_or_default();
                row["target_id"] == target
                    && arguments["operation"] == operation
                    && force.is_none_or(|force| arguments["force"] == force)
            })
            .collect();
        assert!(!matching.is_empty(), "no {operation} row for {target}");
        matching[0]
    };
    let applied = |row: &Value| {
        assert_eq!(row["status"], "success", "{row}");
        assert!(row["error_message"].is_null(), "{row}");
    };
    let refused_with = |row: &Value, code: &str| {
        assert_eq!(row["status"], "failure", "{row}");
        let message = row["error_message"].as_str().expect("refusal text");
        assert!(message.contains(code), "{row}");
    };
    applied(row("add", "alpha", None));
    refused_with(row("add", "alpha-again", None), "host_exists");
    refused_with(row("add", "ALPHA", None), "host_name_conflict");
    for (raw_name, expected_target, expected_error) in [
        ("", "beta", "machine_name must not be empty"),
        ("   ", "beta", "machine_name must not be empty"),
        (" ALPHA ", "ALPHA", "host_name_conflict"),
    ] {
        let matching: Vec<_> = rows
            .iter()
            .filter(|row| {
                let arguments: Value =
                    serde_json::from_str(row["arguments_json"].as_str().unwrap_or("null"))
                        .unwrap_or_default();
                arguments["operation"] == "add"
                    && arguments["ssh"] == "beta"
                    && arguments["name"] == raw_name
            })
            .collect();
        assert_eq!(
            matching.len(),
            1,
            "expected one add audit row for name {raw_name:?}, got {matching:?}"
        );
        let audit_row = matching[0];
        assert_eq!(audit_row["target_id"], expected_target, "{audit_row}");
        refused_with(audit_row, expected_error);
    }
    refused_with(row("add", "myself", None), "host_is_local");
    refused_with(row("add", "nowhere", None), "unreachable");
    applied(row("add", "build-box", None));
    applied(row("rename", "alpha", None));
    let rename_arguments: Value = serde_json::from_str(
        row("rename", "alpha", None)["arguments_json"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(rename_arguments["name"], "primary");
    refused_with(row("rename", "primary", None), "host_name_conflict");
    refused_with(row("remove", "primary", Some(false)), "host_in_use");
    applied(row("remove", "primary", Some(true)));
    refused_with(row("remove", "local-box", None), "host_is_local");
    let session = rows[0]["session_id"].as_str().expect("session");
    assert!(session.starts_with("web-operator"), "{session}");
    for row in rows {
        assert_eq!(row["command"], "dashboard.operations", "{row}");
        assert_eq!(row["session_id"], session, "one dashboard session: {row}");
        assert_ne!(
            row["status"], "denied",
            "authorization keeps its own record"
        );
    }
}

/// The dashboard's host-edit audit rows, oldest first.
fn host_edit_rows(fleet: &Fleet) -> Vec<Value> {
    let output = fleet.orbit_ok(
        &fleet.local_repo,
        &[
            "audit",
            "list",
            "--kind",
            "host.edit",
            "--limit",
            "200",
            "--json",
        ],
    );
    let listed: Value = serde_json::from_slice(&output.stdout).expect("audit list JSON");
    let mut rows = listed
        .as_array()
        .cloned()
        .unwrap_or_else(|| listed["events"].as_array().cloned().expect("audit rows"));
    rows.reverse();
    rows
}

#[test]
fn dashboard_host_list_follows_cli_edits_and_keeps_the_last_valid_host_file() {
    let fleet = Fleet::new();
    let alpha = fleet.install("alpha", "alpha", "AL");
    fleet.route("alpha", &alpha, "plain");
    let dashboard = Dashboard::start(&fleet, true);

    let first = ok(dashboard.get("/api/hosts?probe=false"));
    assert_eq!(first["hosts"].as_array().map(Vec::len), Some(1), "{first}");

    // A CLI edit shows on the next refresh, without a restart.
    fleet.json(&["host", "add", "alpha", "--json"]);
    let added = ok(dashboard.get("/api/hosts?probe=false"));
    assert_eq!(
        host_row(&added, "alpha")["machine_id"],
        alpha.machine_id.as_str()
    );
    let generation = added["generation"].as_u64().expect("generation");
    assert!(generation > first["generation"].as_u64().expect("generation"));
    assert!(added["load_error"].is_null());
    let unchanged = ok(dashboard.get("/api/hosts?probe=false"));
    assert_eq!(
        unchanged["generation"], generation,
        "an unchanged file is not reloaded"
    );

    // A file that fails to load is reported beside the last valid snapshot.
    let valid = fleet.hosts_bytes().expect("hosts.toml");
    fs::write(
        fleet.hosts_file(),
        [valid.as_slice(), b"surprise = true\n"].concat(),
    )
    .expect("break hosts.toml");
    let broken = ok(dashboard.get("/api/hosts?probe=false"));
    assert_eq!(broken["load_error"]["code"], "invalid_input", "{broken}");
    assert!(
        broken["load_error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("hosts.toml")),
        "{broken}"
    );
    assert_eq!(broken["generation"], generation, "{broken}");
    assert_eq!(
        host_row(&broken, "alpha")["machine_id"],
        alpha.machine_id.as_str(),
        "the last valid snapshot stays in use"
    );
    let (code, _) = fleet.refused(&["host", "list"]);
    assert_eq!(
        broken["load_error"]["code"],
        code.as_str(),
        "the CLI's code"
    );

    fs::write(fleet.hosts_file(), &valid).expect("repair hosts.toml");
    let repaired = ok(dashboard.get("/api/hosts?probe=false"));
    assert!(repaired["load_error"].is_null(), "{repaired}");
    assert!(repaired["generation"].as_u64().expect("generation") > generation);
}
