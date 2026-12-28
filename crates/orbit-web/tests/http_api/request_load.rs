//! A burst of page loads against busy database readers.
//!
//! Twelve browser pages once left the live dashboard unresponsive for eleven
//! minutes after they had all closed: every read they started kept its place
//! in the reader queue. The server child here holds every reader of its own
//! database, so which reads can finish is decided by the test and not by load.

use std::io::Write;
use std::net::TcpStream;
use std::time::{Duration, Instant};

use super::support::{Fixture, ReaderHold, Server, error_code, isolated, json_ok};

/// Reads the server runs at once.
const PLACES: usize = 16;

/// How soon abandoned work must be gone. Far under the 30 s a read waits for
/// a database reader before it gives up by itself.
const PROMPT: Duration = Duration::from_secs(10);

/// Needs a database reader.
const STORE_READ: &str = "/api/audit?workspace=ws_http_fixture&limit=1";

/// Needs a place but no database reader.
const FILE_READ: &str = "/api/hosts?probe=false";

/// Send one store read and leave its connection open, unanswered.
fn open_page(server: &Server) -> TcpStream {
    let authority = server.origin.strip_prefix("http://").unwrap();
    let mut page = TcpStream::connect(authority).unwrap();
    write!(
        page,
        "GET {STORE_READ} HTTP/1.1\r\nHost: {authority}\r\n\r\n"
    )
    .unwrap();
    page
}

/// Repeat the reader-free read until it answers `status`.
fn file_read_until(server: &Server, status: u16) -> reqwest::blocking::Response {
    let started = Instant::now();
    loop {
        let response = server.get(FILE_READ);
        if response.status().as_u16() == status {
            return response;
        }
        assert!(
            started.elapsed() < PROMPT,
            "{FILE_READ} still answers {} after {PROMPT:?}, expected {status}",
            response.status()
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn reads_of_departed_clients_free_the_server_while_readers_stay_blocked() {
    isolated(
        "request_load::reads_of_departed_clients_free_the_server_while_readers_stay_blocked",
        || {
            let fixture = Fixture::new();
            let hold = ReaderHold::new(&fixture);
            let server = fixture.server_with_envs(false, &[hold.env()]);
            json_ok(server.get(STORE_READ));
            hold.take();

            // As many pages as the server runs at once, all stuck on a reader:
            // one more read is told so, plainly.
            let pages: Vec<_> = (0..PLACES).map(|_| open_page(&server)).collect();
            let refused = file_read_until(&server, 503);
            assert!(refused.headers().contains_key("retry-after"));
            error_code(refused, 503, "server_busy");

            // The clients leave. Their work ends though no reader came back.
            drop(pages);
            json_ok(file_read_until(&server, 200));

            hold.release();
            json_ok(server.get(STORE_READ));
        },
    );
}
