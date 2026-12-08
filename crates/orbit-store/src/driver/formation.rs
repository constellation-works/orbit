//! Read the seat associated with a native session in a local Formation room.

use rusqlite::{Connection, OpenFlags};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Look up the current seat using Formation's session pointer and room store.
/// The caller supplies a host-local session ID. Missing or unreadable
/// Formation state leaves the record's seat unspecified.
pub fn formation_session_seat(home: &Path, session_id: &str) -> Option<(String, String)> {
    if !valid_name(session_id) {
        return None;
    }
    let pointer = home.join("sessions").join(session_id);
    let mut content = String::new();
    if !pointer.symlink_metadata().ok()?.is_file() {
        return None;
    }
    std::fs::File::open(&pointer)
        .ok()?
        .take(4097)
        .read_to_string(&mut content)
        .ok()?;
    if content.len() > 4096 {
        return None;
    }
    let room = content.trim();
    let directory = if valid_name(room) {
        home.join("rooms").join(room)
    } else if Path::new(room).is_absolute() {
        PathBuf::from(room)
    } else {
        return None;
    };

    let database = directory.join("inbox.sqlite3");
    if !database.symlink_metadata().ok()?.is_file() {
        return None;
    }
    let db = Connection::open_with_flags(database, OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
    db.busy_timeout(Duration::from_millis(50)).ok()?;
    let seat: String = db
        .query_row(
            "SELECT name FROM seats WHERE session_id = ?1",
            [session_id],
            |row| row.get(0),
        )
        .ok()?;
    if !valid_name(&seat) {
        return None;
    }
    Some((room.to_owned(), seat))
}

fn valid_name(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}
