//! Press binding through the public server entry point: the gate an
//! operator dashboard enforces, the tickets that enrol a browser, and "Add a
//! browser", which mints one from an enrolled browser.

use orbit_common::EnvSnapshot;
use reqwest::blocking::{Client, Response};
use serde_json::json;
use std::fs;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, TcpListener};
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use super::host_forward::{StubSsh, port, write_hosts};
use super::support::{
    Fixture, PRESS_TOKEN_HEADER as TOKEN_HEADER, Server, error_code, executable_stub_dir, isolated,
    json_ok, server_booted_without_press_key,
};

const TASKS: &str = "/api/tasks?workspace=ws_http_fixture";

const TRUSTED_HOST: &str = "dash.tailnet.ts.net";

const TRUSTED_LOGIN: &str = "alice@example.com";

/// The desktop opener, as a stub: it records its arguments in `opened` and
/// exits with the status its `status` file holds.
const OPENER_STUB: &str = r#"#!/bin/sh
printf '%s\n' "$@" > "$(dirname "$0")/opened"
exit "$(cat "$(dirname "$0")/status")"
"#;

/// The fixture server's home is the fixture root, so its press key is there.
fn host_env(fixture: &Fixture) -> EnvSnapshot {
    EnvSnapshot::from_vars([("HOME", fixture.path(""))])
}

/// What `orbit web open --no-open` returns, cut down to the ticket.
fn open_ticket(fixture: &Fixture, reset: bool) -> String {
    let args = orbit_web::OpenArgs {
        no_open: true,
        host: None,
        port: 7878,
        bind: Ipv4Addr::LOCALHOST.into(),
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
    server
        .unenrolled_request("POST", "/api/session")
        .header("origin", &server.origin)
        .json(&json!({ "ticket": ticket }))
        .send()
        .unwrap()
}

fn enrol(server: &Server, ticket: &str) -> String {
    json_ok(trade(server, ticket))["token"]
        .as_str()
        .expect("a press token")
        .to_string()
}

fn write(server: &Server, token: Option<&str>) -> Response {
    let mut request = server
        .unenrolled_request("POST", TASKS)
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

fn trust_host(fixture: &Fixture) {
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
}

/// "Add a browser" from the fixture's enrolled browser, at `path`.
fn add_a_browser(server: &Server, path: &str) -> serde_json::Value {
    json_ok(server.send("POST", path, json!({})))
}

fn advertised_write_socket(server: &Server) -> PathBuf {
    let hosts = json_ok(server.get("/api/hosts?probe=false"));
    let socket = hosts["hosts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["local"] == true)
        .unwrap()["write_socket"]
        .as_str()
        .expect("operator server advertises write_socket");
    PathBuf::from(socket)
}

fn assert_socket_in_run_dir(fixture: &Fixture, socket: &Path) {
    let run = fixture.path(".orbit/run");
    let socket_dir = socket.parent().expect("socket directory");
    assert_eq!(socket_dir.parent(), Some(run.as_path()), "{socket:?}");
    let mode = |path: &Path| fs::symlink_metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&run), 0o700, "run directory mode");
    assert_eq!(mode(socket_dir), 0o700, "per-socket directory mode");
    let metadata = fs::symlink_metadata(socket).unwrap();
    assert!(metadata.file_type().is_socket(), "{socket:?}");
    assert_eq!(mode(socket), 0o600, "forward socket mode");
}

#[test]
fn enforcing_gate_takes_a_write_only_with_a_token_from_a_traded_ticket() {
    isolated(
        "press_binding::enforcing_gate_takes_a_write_only_with_a_token_from_a_traded_ticket",
        || {
            let fixture = Fixture::new();
            trust_host(&fixture);
            let mut server = fixture.server(true);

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
                    .unenrolled_request("POST", TASKS)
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
            let (payload, signature) = token.split_once('.').expect("signed token");
            assert_eq!(payload.len(), 48, "mint time and random identifier");
            refused(write(
                &server,
                Some(&format!("{}.{}", &payload[16..], signature)),
            ));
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

            // Exercise the real gate with signed fixture tokens, without sleeping.
            let token_at = |issued| {
                orbit_web::press_test_support::token_issued_at(&host_env(&fixture), issued).unwrap()
            };
            refused(write(&server, Some(&token_at(now - 8 * 3600))));
            refused(write(&server, Some(&token_at(now + 600))));
            json_ok(write(&server, Some(&token_at(now - 7 * 3600))));
            refused(write(&server, Some(&open_ticket(&fixture, false))));

            // The token outlives the server that issued it.
            server.terminate();
            let server = fixture.server(true);
            json_ok(write(&server, Some(&token)));
            error_code(trade(&server, &ticket), 403, "press_ticket_refused");

            // `orbit web open --reset` ends every token on the host, on a
            // running server, and its own ticket enrols again.
            let fresh = open_ticket(&fixture, true);
            refused(write(&server, Some(&token)));
            let token = enrol(&server, &fresh);
            json_ok(write(&server, Some(&token)));

            // "Add a browser": only an enrolled browser mints a ticket for
            // another one.
            let mint = |token: Option<&str>| {
                let mut request = server
                    .unenrolled_request("POST", "/api/session/ticket")
                    .header("origin", &server.origin)
                    .json(&json!({}));
                if let Some(token) = token {
                    request = request.header(TOKEN_HEADER, token);
                }
                request.send().unwrap()
            };
            refused(mint(None));
            let added = json_ok(mint(Some(&token)));
            // The URL names the trusted host, and the code carries it.
            assert_eq!(added["trusted_host"], TRUSTED_HOST, "{added}");
            let url = added["url"].as_str().unwrap();
            assert!(
                url.starts_with(&format!("https://{TRUSTED_HOST}/#press-ticket=")),
                "{added}"
            );
            assert_eq!(added["expires_in_seconds"], 300, "{added}");
            let size = added["qr"]["size"].as_i64().unwrap();
            // A QR code of version v is 17 + 4v modules, here with four of
            // quiet zone on each side.
            assert!(size > 8 + 17 && (size - 8 - 17) % 4 == 0, "{added}");
            assert!(
                added["qr"]["path"]
                    .as_str()
                    .is_some_and(|path| path.starts_with('M')),
                "{added}"
            );
            // A phone that opens the URL through the trusted host trades it
            // there and presses.
            let phone = |method: &str, path: &str, body: serde_json::Value, token: Option<&str>| {
                let mut request = server
                    .unenrolled_request(method, path)
                    .header("host", TRUSTED_HOST)
                    .header("tailscale-user-login", TRUSTED_LOGIN)
                    .header("origin", format!("https://{TRUSTED_HOST}"))
                    .json(&body);
                if let Some(token) = token {
                    request = request.header(TOKEN_HEADER, token);
                }
                request.send().unwrap()
            };
            let traded = json_ok(phone(
                "POST",
                "/api/session",
                json!({ "ticket": ticket_in(url) }),
                None,
            ));
            let phone_token = traded["token"].as_str().unwrap();
            let task = json!({
                "title": "Phone press",
                "description": "HTTP press test",
                "acceptance_criteria": ["The phone presses"],
                "complexity": "low",
            });
            refused(phone("POST", TASKS, task.clone(), None));
            json_ok(phone("POST", TASKS, task, Some(phone_token)));
        },
    );
}

#[test]
fn enforcing_gate_keeps_an_enrolment_while_it_cannot_read_the_press_key() {
    isolated(
        "press_binding::enforcing_gate_keeps_an_enrolment_while_it_cannot_read_the_press_key",
        || {
            let fixture = Fixture::new();
            let mut server = fixture.server(true);
            let ticket = open_ticket(&fixture, false);
            let token = enrol(&server, &ticket);
            json_ok(write(&server, Some(&token)));

            let key = fixture.path(".orbit/run/press.key");
            let kept = fixture.path(".orbit/run/press.key.kept");
            let unavailable = |response: Response| {
                let body = error_code(response, 503, "press_verification_unavailable");
                assert!(
                    body["error"]
                        .as_str()
                        .is_some_and(|error| error.contains("enrolment is kept")),
                    "the refusal must say the enrolment stands: {body}"
                );
            };

            // A key that cannot be read refuses every write, closed, and does
            // not say the token is wrong.
            fs::rename(&key, &kept).unwrap();
            unavailable(write(&server, Some(&token)));
            unavailable(write(&server, Some("not-a-token")));
            fs::write(&key, "not a press key\n").unwrap();
            fs::set_permissions(&key, fs::Permissions::from_mode(0o600)).unwrap();
            unavailable(write(&server, Some(&token)));
            // With no token the write is still plainly unenrolled.
            refused(write(&server, None));

            // The same key readable again admits the same token, with no new
            // enrolment.
            fs::rename(&kept, &key).unwrap();
            json_ok(write(&server, Some(&token)));
            // A readable key still names a wrong token as refused.
            refused(write(
                &server,
                Some(&format!("{}.{}", "0".repeat(32), "0".repeat(64))),
            ));
            server.terminate();
        },
    );
}

#[test]
fn operator_server_booted_without_a_readable_press_key_says_restart_not_retry() {
    isolated(
        "press_binding::operator_server_booted_without_a_readable_press_key_says_restart_not_retry",
        || {
            let fixture = Fixture::new();
            let mut server = fixture.server(true);
            let token = enrol(&server, &open_ticket(&fixture, false));
            json_ok(write(&server, Some(&token)));
            server.terminate();

            // The key goes bad while the dashboard is down, so this start reads
            // no press key and has nothing to check a token against.
            let key = fixture.path(".orbit/run/press.key");
            let original = fs::read(&key).unwrap();
            fs::write(&key, "not a press key\n").unwrap();
            fs::set_permissions(&key, fs::Permissions::from_mode(0o600)).unwrap();
            let mut server = server_booted_without_press_key(&fixture);

            // This server never re-reads its key, so a retry cannot succeed: the
            // refusal must say to restart, not to try again.
            let body = error_code(
                write(&server, Some(&token)),
                503,
                "press_verification_unavailable",
            );
            assert!(
                body["error"]
                    .as_str()
                    .is_some_and(|error| !error.contains("try the write again")),
                "a key unreadable at start must not promise a retry: {body}"
            );
            assert!(
                body["remedy"]
                    .as_str()
                    .is_some_and(|remedy| remedy.contains("restart")),
                "the remedy must name the restart that recovers the write: {body}"
            );
            server.terminate();

            // Restarting with the key readable again admits the same token.
            fs::write(&key, &original).unwrap();
            let mut server = fixture.server(true);
            json_ok(write(&server, Some(&token)));
            server.terminate();
        },
    );
}

#[test]
fn a_server_refuses_an_unenrolled_write_and_hands_its_browser_a_ticket_in_a_private_file() {
    isolated(
        "press_binding::a_server_refuses_an_unenrolled_write_and_hands_its_browser_a_ticket_in_a_private_file",
        || {
            for operator in [true, false] {
                let fixture = Fixture::new();
                let bin_temp = executable_stub_dir();
                let bin = bin_temp.path().to_path_buf();
                assert!(!bin.starts_with(fixture.path("")));
                if operator && !fixture.has_forward_socket() {
                    continue;
                }
                let opener = bin.join(opener_name());
                let opened = bin.join("opened");
                fs::write(
                &opener,
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$0.tmp\" && mv \"$0.tmp\" \"$(dirname \"$0\")/opened\"\n",
            )
            .unwrap();
                fs::set_permissions(&opener, fs::Permissions::from_mode(0o755)).unwrap();
                let server = fixture.server_with_path_envs(
                    operator,
                    &bin,
                    &[("ORBIT_HTTP_OPEN", std::ffi::OsStr::new("1"))],
                );

                // With or without `--operator`, a server refuses a write with no
                // token, or one that is not this host's.
                refused(write(&server, None));
                refused(write(&server, Some("not-a-token")));

                let run = fixture.path(".orbit/run");
                let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
                assert_eq!(mode(&run), 0o700, "press key directory");
                assert_eq!(mode(&run.join("press.key")), 0o600, "press key");
                if operator {
                    assert_socket_in_run_dir(&fixture, &advertised_write_socket(&server));
                }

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
                // The file leads to this server with a ticket that enrols, and
                // the browser it enrols presses.
                let token = enrol(&server, &ticket);
                json_ok(write(&server, Some(&token)));
            }
        },
    );
}

fn opener_name() -> &'static str {
    if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    }
}

/// Puts `bin` first on this process's `PATH`, so the opener that
/// `open_dashboard` starts is the stub.
fn stub_first_on_path(bin: &Path) {
    let path = std::env::join_paths(std::iter::once(bin.to_path_buf()).chain(
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()),
    ))
    .unwrap();
    // SAFETY: this runs only in an `isolated` child, a test process that runs
    // this one test (`--exact`, `--test-threads=1`). No other thread reads the
    // environment while it is written.
    unsafe { std::env::set_var("PATH", path) };
}

/// The arguments the stub opener recorded, and the launch file they name,
/// which must sit in `run` with owner-only mode.
fn launcher_arguments(bin: &Path, run: &Path) -> (String, PathBuf) {
    let arguments = fs::read_to_string(bin.join("opened")).unwrap();
    let launch = PathBuf::from(arguments.trim_end());
    assert_eq!(launch.parent(), Some(run), "{arguments}");
    assert_eq!(
        fs::metadata(&launch).unwrap().permissions().mode() & 0o777,
        0o600,
        "launch file"
    );
    (arguments, launch)
}

/// Installs a stub opener first on `PATH` and returns its directory and the
/// file holding its exit status, which a test rewrites to refuse or take the
/// launch file.
fn stub_launcher(exit_status: &str) -> (tempfile::TempDir, PathBuf, PathBuf) {
    let temp = executable_stub_dir();
    let bin = temp.path().to_path_buf();
    let opener = bin.join(opener_name());
    fs::write(&opener, OPENER_STUB).unwrap();
    fs::set_permissions(&opener, fs::Permissions::from_mode(0o755)).unwrap();
    let status = bin.join("status");
    fs::write(&status, exit_status).unwrap();
    stub_first_on_path(&bin);
    // On macOS a fresh executable's first exec can outlast the
    // launcher's exit window on a loaded host; prime it so the window
    // times the refusal, not the assessment.
    orbit_common::test_env::prime_executable(&mut std::process::Command::new(&opener));
    (temp, bin, status)
}

/// The command a diagnostic quotes as its remedy: the text between the first
/// pair of backticks after `run `.
fn quoted_remedy(message: &str) -> &str {
    message
        .split_once("run `")
        .and_then(|(_, rest)| rest.split_once('`'))
        .map(|(remedy, _)| remedy)
        .unwrap_or_else(|| panic!("the error quotes its remedy: {message}"))
}

/// `orbit web open` reports a launcher that refuses the private launch file,
/// and a launcher that takes it opens with the ticket only in that file. The
/// destination is not the loopback default, so the remedy must reach that
/// destination.
#[test]
fn orbit_web_open_reports_a_launcher_that_refuses_the_launch_file() {
    isolated(
        "press_binding::orbit_web_open_reports_a_launcher_that_refuses_the_launch_file",
        || {
            let fixture = Fixture::new();
            let (_bin_temp, bin, status) = stub_launcher("0\n");
            // This host's press key, which the launch file's ticket is minted under.
            open_ticket(&fixture, true);
            let run = fixture.path(".orbit/run");
            let open = || {
                orbit_web::open_dashboard(
                    &orbit_web::OpenArgs {
                        no_open: false,
                        host: None,
                        port: 8080,
                        bind: Ipv6Addr::LOCALHOST.into(),
                        reset: false,
                    },
                    None,
                    &host_env(&fixture),
                )
            };

            // A launcher that refuses the launch file fails the open: the error
            // quotes a `--no-open` remedy for the same IPv6 destination, and no
            // opened receipt comes back.
            fs::write(&status, "3\n").unwrap();
            let error = open()
                .err()
                .expect("a refused launch file must not report an opened browser");
            let message = error.to_string();
            let remedy = quoted_remedy(&message);
            assert_eq!(
                remedy, "orbit web open --no-open --bind ::1 --port 8080",
                "{message}"
            );
            // The flags the remedy names mint a ticket for the listener it names.
            let url = orbit_web::open_dashboard(
                &orbit_web::OpenArgs {
                    no_open: true,
                    host: None,
                    port: 8080,
                    bind: Ipv6Addr::LOCALHOST.into(),
                    reset: false,
                },
                None,
                &host_env(&fixture),
            )
            .unwrap()
            .ticket_url
            .expect("--no-open returns the ticket URL");
            assert_eq!(
                url::Url::parse(&url)
                    .unwrap()
                    .origin()
                    .ascii_serialization(),
                "http://[::1]:8080",
                "{url}"
            );
            let (arguments, launch) = launcher_arguments(&bin, &run);
            let ticket = ticket_in(&fs::read_to_string(&launch).unwrap());
            assert!(
                !message.contains(&ticket),
                "the error must not carry the ticket: {message}"
            );
            assert!(
                !arguments.contains(&ticket) && !arguments.contains("press-ticket"),
                "a ticket in the launcher's arguments is readable by other processes: {arguments}"
            );

            // The same launcher taking the file: an opened receipt, and the
            // ticket reaches the browser only through the file.
            fs::write(&status, "0\n").unwrap();
            let receipt = open().unwrap();
            assert!(
                receipt.ticket_url.is_none(),
                "an opened browser returns no URL"
            );
            assert_eq!(receipt.dashboard, "http://[::1]:8080");
            let (arguments, launch) = launcher_arguments(&bin, &run);
            let ticket = ticket_in(&fs::read_to_string(&launch).unwrap());
            assert!(
                !arguments.contains(&ticket) && !arguments.contains("press-ticket"),
                "a ticket in the launcher's arguments is readable by other processes: {arguments}"
            );
        },
    );
}

/// A refused launch for `--host` quotes the trusted host and the `--root` that
/// checked it, so the remedy reaches that host rather than this host's loopback
/// dashboard.
#[test]
fn orbit_web_open_remedy_for_a_refused_launch_names_the_trusted_host() {
    isolated(
        "press_binding::orbit_web_open_remedy_for_a_refused_launch_names_the_trusted_host",
        || {
            let fixture = Fixture::new();
            trust_host(&fixture);
            let (_bin_temp, _bin, _status) = stub_launcher("3\n");
            // This host's press key, which the launch file's ticket is minted under.
            open_ticket(&fixture, true);
            let open = |no_open: bool| {
                orbit_web::open_dashboard(
                    &orbit_web::OpenArgs {
                        no_open,
                        host: Some(TRUSTED_HOST.to_string()),
                        port: 7878,
                        bind: Ipv4Addr::LOCALHOST.into(),
                        reset: false,
                    },
                    Some(&fixture.global),
                    &host_env(&fixture),
                )
            };

            let error = open(false)
                .err()
                .expect("a refused launch file must not report an opened browser");
            let message = error.to_string();
            let root = fixture.global.display();
            assert_eq!(
                quoted_remedy(&message),
                format!("orbit web open --no-open --host {TRUSTED_HOST} --root {root}"),
                "{message}"
            );
            let url = open(true)
                .unwrap()
                .ticket_url
                .expect("--no-open returns the ticket URL");
            assert_eq!(
                url::Url::parse(&url)
                    .unwrap()
                    .origin()
                    .ascii_serialization(),
                format!("https://{TRUSTED_HOST}"),
                "{url}"
            );
        },
    );
}

/// The ticket URL `orbit web open --no-open` writes for a loopback dashboard
/// has that dashboard's origin, and its ticket enrols there: on the IPv6
/// listener the URL must name `[::1]`, not the IPv4 default.
#[test]
fn open_writes_the_origin_of_the_loopback_listener_it_is_told_to_reach() {
    isolated(
        "press_binding::open_writes_the_origin_of_the_loopback_listener_it_is_told_to_reach",
        || {
            for (listener, bind) in [
                ("127.0.0.1", IpAddr::V4(Ipv4Addr::LOCALHOST)),
                ("::1", IpAddr::V6(Ipv6Addr::LOCALHOST)),
            ] {
                let fixture = Fixture::new();
                let server = fixture
                    .server_with_envs(true, &[("ORBIT_HTTP_HOST", std::ffi::OsStr::new(listener))]);
                let args = orbit_web::OpenArgs {
                    no_open: true,
                    host: None,
                    port: port(&server),
                    bind,
                    reset: false,
                };
                let receipt = orbit_web::open_dashboard(&args, None, &host_env(&fixture)).unwrap();
                let url = receipt
                    .ticket_url
                    .expect("--no-open returns the ticket URL");

                assert_eq!(receipt.dashboard, server.origin, "listener {listener}");
                let parsed = url::Url::parse(&url).unwrap();
                assert_eq!(
                    parsed.origin().ascii_serialization(),
                    server.origin,
                    "listener {listener}: {url}"
                );
                // The ticket enrols on the socket the URL names.
                enrol(&server, &ticket_in(&url));
            }

            // Only the listener addresses `orbit web serve` can bind name
            // this host's own dashboard: any other 127/8 address mints a
            // ticket for a URL no dashboard serves.
            let fixture = Fixture::new();
            for bind in ["127.0.0.2", "0.0.0.0", "192.0.2.1", "::", "2001:db8::1"] {
                let args = orbit_web::OpenArgs {
                    no_open: true,
                    host: None,
                    port: 7878,
                    bind: bind.parse().unwrap(),
                    reset: false,
                };
                let error = orbit_web::open_dashboard(&args, None, &host_env(&fixture))
                    .err()
                    .unwrap_or_else(|| panic!("--bind {bind} is refused"));
                assert!(
                    error.to_string().contains("loopback"),
                    "--bind {bind}: {error}"
                );
            }
        },
    );
}

#[test]
fn enforcing_gate_admits_the_forward_socket_and_refuses_writes_without_one() {
    isolated(
        "press_binding::enforcing_gate_admits_the_forward_socket_and_refuses_writes_without_one",
        || {
            let b = Fixture::host("hostb", "HB");
            if !b.has_forward_socket() {
                return;
            }
            let b_server = b.server(true);
            let b_socket = advertised_write_socket(&b_server);
            assert_socket_in_run_dir(&b, &b_socket);

            // With the gate enforcing on B, a tokenless write over B's TCP
            // listener is refused, while the same write over B's owner-only
            // forward socket in `~/.orbit/run` succeeds with no token.
            refused(write(&b_server, None));
            let socket_client = Client::builder()
                .unix_socket(b_socket.as_path())
                .timeout(orbit_common::test_env::FIXTURE_STEP_DEADLINE)
                .build()
                .unwrap();
            let direct_socket_write = socket_client
                .post(format!("{}{TASKS}", b_server.origin))
                .header("origin", &b_server.origin)
                .json(&json!({
                    "title": "Socket press",
                    "description": "Direct forward-socket write",
                    "acceptance_criteria": ["Admitted without a press token"],
                    "complexity": "low",
                }))
                .send()
                .unwrap();
            json_ok(direct_socket_write);

            // Host C runs without `--operator`, so it advertises no forward socket.
            let c = Fixture::host("hostc", "HC");
            let c_server = c.server(false);

            // Host D simulates a pre-stage-2 remote advertising a `/tmp` socket
            // and counts any TCP write that reaches it.
            let legacy_writes = Arc::new(AtomicUsize::new(0));
            let counted_writes = Arc::clone(&legacy_writes);
            let d_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            let d_port = d_listener.local_addr().unwrap().port();
            let legacy_socket = format!("/tmp/orbit-web-forward-{}/http.sock", "0".repeat(32));
            let d_identity = json!({
                "hosts": [{
                    "local": true,
                    "machine_id": "hm_legacy_hostd",
                    "write_socket": legacy_socket,
                }]
            })
            .to_string();
            thread::spawn(move || {
                for stream in d_listener.incoming() {
                    let Ok(mut stream) = stream else { break };
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                    let mut buf = [0u8; 4096];
                    let n = stream.read(&mut buf).unwrap_or(0);
                    let request = &buf[..n];
                    let (headers, body) = if request.starts_with(b"GET /healthz ") {
                        ("", String::new())
                    } else if request.starts_with(b"GET /api/hosts?probe=false ") {
                        ("Content-Type: application/json\r\n", d_identity.clone())
                    } else if request.starts_with(b"GET /api/tasks") {
                        ("Content-Type: application/json\r\n", json!([]).to_string())
                    } else {
                        counted_writes.fetch_add(1, Ordering::SeqCst);
                        (
                            "Content-Type: application/json\r\n",
                            json!({"unexpected": "tcp_write"}).to_string(),
                        )
                    };
                    let _ = write!(
                        stream,
                        "HTTP/1.1 200 OK\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                }
            });

            let a = Fixture::new();
            write_hosts(
                &a,
                &[
                    ("hostb", &b.machine_id(), "hostb-ssh", "HB"),
                    ("hostc", &c.machine_id(), "hostc-ssh", "HC"),
                    ("hostd", "hm_legacy_hostd", "hostd-ssh", "HD"),
                ],
            );
            let stub = StubSsh::new(json!({
                "hostb-ssh": {"attach": port(&b_server), "spawn": null},
                "hostc-ssh": {"attach": port(&c_server), "spawn": null},
                "hostd-ssh": {"attach": d_port, "spawn": null},
            }));
            let a_server = a.server_with_path(true, stub.bin());
            let forwarded_on =
                |host: &str| format!("/api/on/{host}/tasks?workspace=ws_http_fixture");
            let payload = json!({
                "title": "Forwarded press",
                "description": "Cross-host write",
                "acceptance_criteria": ["Travels only over the forward socket"],
                "complexity": "low",
            });

            // Serving dashboard A checks its own press token before forwarding.
            let unpressed = a_server
                .unenrolled_request("POST", &forwarded_on("hostb"))
                .header("origin", &a_server.origin)
                .json(&payload)
                .send()
                .unwrap();
            refused(unpressed);
            assert!(
                stub.calls().is_empty(),
                "serving press gate refuses before ssh"
            );

            let a_ticket = open_ticket(&a, false);
            let a_token = enrol(&a_server, &a_ticket);
            // A's token is minted under A's press key, so B rejects it on TCP.
            refused(write(&b_server, Some(&a_token)));

            // With A's press token, A forwards over SSH stream-local to B's
            // `~/.orbit/run` forward socket; B has no enrolled token and admits
            // `AuthenticatedForward` without A's token crossing hosts.
            let forwarded_b = a_server
                .unenrolled_request("POST", &forwarded_on("hostb"))
                .header("origin", &a_server.origin)
                .header(TOKEN_HEADER, &a_token)
                .json(&payload)
                .send()
                .unwrap();
            let created = json_ok(forwarded_b);
            assert!(
                created["id"]
                    .as_str()
                    .is_some_and(|id| id.starts_with("HB-")),
                "{created}"
            );

            // Remotes without an accepted `~/.orbit/run` forward socket keep
            // serving forwarded reads, while forwarded writes are refused
            // before sending and never travel over TCP.
            for (host, ssh_host, expected_cause) in [
                ("hostc", "hostc-ssh", "orbit web serve --operator"),
                ("hostd", "hostd-ssh", "~/.orbit/run"),
            ] {
                assert!(
                    a_server.get(&forwarded_on(host)).status().is_success(),
                    "forwarded read to {host} must succeed"
                );
                let denied = a_server
                    .unenrolled_request("POST", &forwarded_on(host))
                    .header("origin", &a_server.origin)
                    .header(TOKEN_HEADER, &a_token)
                    .json(&payload)
                    .send()
                    .unwrap();
                let body = error_code(denied, 403, "forward_socket_unavailable");
                assert_eq!(body["host"], host, "{body}");
                assert!(
                    body["error"]
                        .as_str()
                        .is_some_and(|message| message.contains(expected_cause)),
                    "refusal for {host} must name `{expected_cause}`: {body}"
                );
                assert!(
                    !stub.calls().iter().any(|call| {
                        call["host"] == ssh_host
                            && call["argv"]
                                .as_array()
                                .unwrap()
                                .iter()
                                .any(|arg| arg.as_str().is_some_and(|s| s.contains("/.orbit/run/")))
                    }),
                    "no stream-local ssh child may start for {host}"
                );
            }
            assert_eq!(
                legacy_writes.load(Ordering::SeqCst),
                0,
                "no forwarded write may travel over the TCP tunnel"
            );
            assert!(
                orbit_core::app::task::list_tasks(c.runtime.stored())
                    .unwrap()
                    .is_empty(),
                "C must store no task"
            );
            assert_eq!(
                orbit_core::app::task::list_tasks(b.runtime.stored())
                    .unwrap()
                    .len(),
                2,
                "B stores the direct socket write and the forwarded press"
            );

            // "Add a browser" for B from A's enrolled browser: A forwards it
            // to B's forward socket, and B mints the ticket under its own key.
            // B has no trusted host, so the URL is B's loopback address.
            let mint_on_b = "/api/on/hostb/session/ticket";
            refused(
                a_server
                    .unenrolled_request("POST", mint_on_b)
                    .header("origin", &a_server.origin)
                    .json(&json!({}))
                    .send()
                    .unwrap(),
            );
            let added = add_a_browser(&a_server, mint_on_b);
            assert!(added["trusted_host"].is_null(), "{added}");
            let url = added["url"].as_str().unwrap();
            assert!(
                url.starts_with(&format!("{}/#press-ticket=", b_server.origin)),
                "{added}"
            );
            // The ticket is B's: A refuses it, B enrols the browser with it.
            error_code(
                trade(&a_server, &ticket_in(url)),
                403,
                "press_ticket_refused",
            );
            let b_token = enrol(&b_server, &ticket_in(url));
            json_ok(write(&b_server, Some(&b_token)));
            // A dashboard without `--operator` enrols browsers for itself.
            let c_ticket = ticket_in(
                add_a_browser(&c_server, "/api/session/ticket")["url"]
                    .as_str()
                    .unwrap(),
            );
            json_ok(write(&c_server, Some(&enrol(&c_server, &c_ticket))));
        },
    );
}

#[test]
fn long_home_refuses_private_forwarding_with_actionable_error() {
    isolated(
        "press_binding::long_home_refuses_private_forwarding_with_actionable_error",
        || {
            // Build homes whose final socket addresses straddle this OS's actual limit.
            // SAFETY: zero is a valid empty Unix address buffer.
            let address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
            let capacity = address.sun_path.len();
            let mut extra_roots = Vec::new();
            let mut home_for = |fixture: &Fixture, socket_len: usize| {
                let suffix_len = "/.orbit/run/fw-00000000/s".len();
                let pad_under = |root: &Path| -> Option<PathBuf> {
                    let prefix_len = root.join("x").to_str()?.len().checked_sub(1)?;
                    let padding = socket_len.checked_sub(suffix_len + prefix_len)?;
                    // `root.join("")` keeps a trailing slash that `Path::join`
                    // collapses, making the socket path one byte shorter.
                    (padding > 0).then(|| root.join("x".repeat(padding)))
                };
                let home = pad_under(&fixture.path("")).unwrap_or_else(|| {
                    let short_root = super::support::short_fixture_dir();
                    let home = pad_under(short_root.path())
                        .expect("short fixture root fits padded forward socket");
                    extra_roots.push(short_root);
                    home
                });
                assert_eq!(
                    home.join(".orbit/run/fw-00000000/s").as_os_str().len(),
                    socket_len
                );
                fs::create_dir_all(&home).unwrap();
                home
            };
            let short = Fixture::host("short", "SH");
            if !short.has_forward_socket() {
                return;
            }
            let short_home = home_for(&short, capacity - 1);
            let short_server = short.server_with_envs(true, &[("HOME", short_home.as_os_str())]);
            assert!(advertised_write_socket(&short_server).exists());

            let remote = Fixture::host("remote", "RE");
            let remote_home = home_for(&remote, capacity);
            let remote_server = remote.server_with_envs(
                true,
                &[
                    ("HOME", remote_home.as_os_str()),
                    ("ORBIT_HTTP_CAPTURE_WARNINGS", std::ffi::OsStr::new("1")),
                ],
            );
            let identity: serde_json::Value =
                remote_server.get("/api/hosts?probe=false").json().unwrap();
            assert!(
                identity["hosts"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|row| row["local"] == true)
                    .unwrap()
                    .get("write_socket")
                    .is_none_or(serde_json::Value::is_null)
            );
            let log = remote_server.output();
            assert!(
                log.contains("socket path is too long") && log.contains("shorter"),
                "{log}"
            );

            let sender = Fixture::new();
            let sender_home = home_for(&sender, capacity);
            write_hosts(
                &sender,
                &[
                    ("short", &short.machine_id(), "short-ssh", "SH"),
                    ("remote", &remote.machine_id(), "remote-ssh", "RE"),
                ],
            );
            let stub = StubSsh::new(json!({
                "short-ssh": {"attach": port(&short_server), "spawn": null},
                "remote-ssh": {"attach": port(&remote_server), "spawn": null},
            }));
            let server = sender.server_with_path_envs(
                true,
                stub.bin(),
                &[("HOME", sender_home.as_os_str())],
            );
            for host in ["short", "remote"] {
                let path = format!("/api/on/{host}/tasks?workspace=ws_http_fixture");
                assert!(server.get(&path).status().is_success());
                let response = server.send(
                    "POST",
                    &path,
                    json!({
                        "title": "refused",
                        "description": "must stay private",
                        "acceptance_criteria": ["no TCP write"],
                        "complexity": "low",
                    }),
                );
                let body: serde_json::Value = response.json().unwrap();
                let message = body["error"].as_str().unwrap();
                assert!(
                    message.contains("shorter") && message.contains("HOME"),
                    "{body}"
                );
            }
            assert!(!stub.calls().iter().any(|call| {
                call["argv"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|arg| arg.as_str().is_some_and(|arg| arg.contains("/.orbit/run/")))
            }));
            assert!(
                orbit_core::app::task::list_tasks(short.runtime.stored())
                    .unwrap()
                    .is_empty()
            );
            assert!(
                orbit_core::app::task::list_tasks(remote.runtime.stored())
                    .unwrap()
                    .is_empty()
            );
        },
    );
}

/// The page measures a token's age on the serving host's clock, read from the
/// `Date` header of `/healthz`, so a browser whose own clock is off still
/// offers the actions the host admits.
#[test]
fn healthz_dates_its_reply_from_the_serving_hosts_clock() {
    isolated(
        "press_binding::healthz_dates_its_reply_from_the_serving_hosts_clock",
        || {
            let fixture = Fixture::new();
            let server = fixture.server(true);
            let response = server.get("/healthz");
            assert!(response.status().is_success());
            let date = response
                .headers()
                .get("date")
                .and_then(|value| value.to_str().ok())
                .expect("a Date header")
                .to_string();
            let served = chrono::DateTime::parse_from_rfc2822(&date).expect("an HTTP date");
            let skew = (chrono::Utc::now() - served.with_timezone(&chrono::Utc)).num_seconds();
            assert!(
                skew.abs() <= 5,
                "the Date header must carry this host's clock: {date}"
            );
        },
    );
}
