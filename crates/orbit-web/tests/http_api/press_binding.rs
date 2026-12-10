//! Press binding through the public server entry point: the refusing gate,
//! which only this fixture can turn on, and what ships beside it.

use orbit_common::Env;
use reqwest::blocking::Response;
use serde_json::json;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use super::support::{Fixture, Server, error_code, isolated, json_ok};

const ENFORCE: (&str, &str) = ("ORBIT_HTTP_PRESS_GATE", "enforce");

const TOKEN_HEADER: &str = "x-orbit-press-token";

const TASKS: &str = "/api/tasks?workspace=ws_http_fixture";

const TRUSTED_HOST: &str = "dash.tailnet.ts.net";

const TRUSTED_LOGIN: &str = "alice@example.com";

/// The fixture server's home is the fixture root, so its press key is there.
fn host_env(fixture: &Fixture) -> Env {
    Env::from_vars([("HOME", fixture.path(""))])
}

/// What `orbit web open --no-open` returns, cut down to the ticket.
fn open_ticket(fixture: &Fixture, reset: bool) -> String {
    let args = orbit_web::OpenArgs {
        no_open: true,
        host: None,
        port: 7878,
        reset,
    };
    let receipt = orbit_web::open_dashboard(&args, None, &host_env(fixture)).unwrap();
    ticket_in(
        &receipt
            .ticket_url
            .expect("--no-open returns the ticket URL"),
    )
}

fn ticket_in(text: &str) -> String {
    let (_, ticket) = text.split_once("#press-ticket=").expect("a ticket URL");
    ticket
        .chars()
        .take_while(|c| c.is_ascii_hexdigit() || *c == '.')
        .collect()
}

fn trade(server: &Server, ticket: &str) -> Response {
    server.send("POST", "/api/session", json!({ "ticket": ticket }))
}

fn enrol(server: &Server, ticket: &str) -> String {
    json_ok(trade(server, ticket))["token"]
        .as_str()
        .expect("a press token")
        .to_string()
}

fn write(server: &Server, token: Option<&str>) -> Response {
    let mut request = server
        .request("POST", TASKS)
        .header("origin", &server.origin)
        .json(&json!({
            "title": "Press fixture",
            "description": "HTTP press test",
            "acceptance_criteria": ["The write lands"],
            "complexity": "low",
        }));
    if let Some(token) = token {
        request = request.header(TOKEN_HEADER, token);
    }
    request.send().unwrap()
}

fn refused(response: Response) {
    let body = error_code(response, 403, "press_token_required");
    assert!(
        body["remedy"]
            .as_str()
            .is_some_and(|remedy| remedy.contains("orbit web open")),
        "the refusal must name the command that enrols a browser: {body}"
    );
}

fn enforcing(fixture: &Fixture) -> Server {
    fixture.server_with_envs(true, &[(ENFORCE.0, std::ffi::OsStr::new(ENFORCE.1))])
}

#[test]
fn enforcing_gate_takes_a_write_only_with_a_token_from_a_traded_ticket() {
    isolated(
        "press_binding::enforcing_gate_takes_a_write_only_with_a_token_from_a_traded_ticket",
        || {
            let fixture = Fixture::new();
            let config = fixture.global.join("config.toml");
            let base = fs::read_to_string(&config).unwrap();
            fs::write(
                &config,
                format!(
                    "{base}\n[machine.web]\ntrusted_hosts = [\"{TRUSTED_HOST}\"]\n\
                     trusted_logins = [\"{TRUSTED_LOGIN}\"]\n"
                ),
            )
            .unwrap();
            let mut server = enforcing(&fixture);

            // Reads are unchanged.
            assert!(server.get(TASKS).status().is_success());

            refused(write(&server, None));
            refused(write(
                &server,
                Some(&format!("{}.{}", "0".repeat(32), "0".repeat(64))),
            ));
            // A local process can forge the identity Tailscale Serve sets; the
            // origin guard admits it, the press gate does not.
            let forged = |token: Option<&str>| {
                let mut request = server
                    .request("POST", TASKS)
                    .header("host", TRUSTED_HOST)
                    .header("tailscale-user-login", TRUSTED_LOGIN)
                    .header("origin", format!("https://{TRUSTED_HOST}"))
                    .json(&json!({
                        "title": "Forged press",
                        "description": "HTTP press test",
                        "acceptance_criteria": ["The write is refused"],
                        "complexity": "low",
                    }));
                if let Some(token) = token {
                    request = request.header(TOKEN_HEADER, token);
                }
                request.send().unwrap()
            };
            refused(forged(None));

            let ticket = open_ticket(&fixture, false);
            let token = enrol(&server, &ticket);
            json_ok(write(&server, Some(&token)));
            json_ok(forged(Some(&token)));

            // A ticket trades once, and only within five minutes.
            error_code(trade(&server, &ticket), 403, "press_ticket_refused");
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_secs();
            let stale =
                orbit_web::press_test_support::ticket_issued_at(&host_env(&fixture), now - 300)
                    .unwrap();
            error_code(trade(&server, &stale), 403, "press_ticket_refused");
            let ahead =
                orbit_web::press_test_support::ticket_issued_at(&host_env(&fixture), now + 600)
                    .unwrap();
            error_code(trade(&server, &ahead), 403, "press_ticket_refused");

            // The token outlives the server that issued it.
            server.terminate();
            let server = enforcing(&fixture);
            json_ok(write(&server, Some(&token)));
            error_code(trade(&server, &ticket), 403, "press_ticket_refused");

            // `orbit web open --reset` ends every token on the host, on a
            // running server, and its own ticket enrols again.
            let fresh = open_ticket(&fixture, true);
            refused(write(&server, Some(&token)));
            let token = enrol(&server, &fresh);
            json_ok(write(&server, Some(&token)));
        },
    );
}

#[test]
fn shipped_gate_refuses_nothing_and_the_ticket_reaches_the_browser_in_a_private_file() {
    isolated(
        "press_binding::shipped_gate_refuses_nothing_and_the_ticket_reaches_the_browser_in_a_private_file",
        || {
            let fixture = Fixture::new();
            let bin = fixture.path("bin");
            fs::create_dir(&bin).unwrap();
            let opener = bin.join(if cfg!(target_os = "macos") {
                "open"
            } else {
                "xdg-open"
            });
            let opened = bin.join("opened");
            fs::write(
                &opener,
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$0.tmp\" && mv \"$0.tmp\" \"$(dirname \"$0\")/opened\"\n",
            )
            .unwrap();
            fs::set_permissions(&opener, fs::Permissions::from_mode(0o755)).unwrap();
            let server = fixture.server_with_path_envs(
                true,
                &bin,
                &[("ORBIT_HTTP_OPEN", std::ffi::OsStr::new("1"))],
            );

            // As shipped, an operator dashboard takes the writes it took
            // before: no token, or one that is not this host's.
            json_ok(write(&server, None));
            json_ok(write(&server, Some("not-a-token")));

            let run = fixture.path(".orbit/run");
            let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&run), 0o700, "press key directory");
            assert_eq!(mode(&run.join("press.key")), 0o600, "press key");

            // The launcher's arguments are visible to every process on the
            // host, so they carry a private file and never the ticket.
            let deadline = Instant::now() + orbit_common::test_env::FIXTURE_STEP_DEADLINE;
            while !opened.exists() {
                assert!(Instant::now() < deadline, "the browser launcher never ran");
                thread::sleep(Duration::from_millis(20));
            }
            let arguments = fs::read_to_string(&opened).unwrap();
            let launch = Path::new(arguments.trim_end());
            assert_eq!(launch.parent(), Some(run.as_path()), "{arguments}");
            assert_eq!(mode(launch), 0o600, "launch file");
            let ticket = ticket_in(&fs::read_to_string(launch).unwrap());
            assert!(
                !arguments.contains(&ticket) && !arguments.contains("press-ticket"),
                "a ticket in the launcher's arguments is readable by other processes: {arguments}"
            );
            // The file leads to this server with a ticket that enrols.
            enrol(&server, &ticket);
        },
    );
}
