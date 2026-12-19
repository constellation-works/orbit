// v115 `remove_path_leases`: the lease notice table goes; reservation rows stay.
use orbit_common::storage::sqlite::ledger::Migration;
use rusqlite::Connection;

use crate::Store;
use crate::driver::sqlite::host::ledger::{
    SUPPORTED_SCHEMA_VERSION, current_schema_version, run_store_migrations,
};
use crate::driver::sqlite::host::schema::*;

const ORBIT_DIR: &str = "/fixture/.orbit";

/// `(reservation id, kind, files, released at)` of every reservation row.
type StoredReservation = (String, String, String, Option<String>);

/// The registry up to, not including, v115.
fn before_remove_path_leases() -> &'static [Migration] {
    let before = MIGRATIONS
        .iter()
        .position(|m| m.name == "remove_path_leases")
        .expect("v115 registered");
    &MIGRATIONS[..before]
}

/// Insert an unreleased reservation row that expires far in the future.
fn seed_reservation(conn: &Connection, reservation_id: &str, kind: &str, files_json: &str) {
    conn.execute(
        "INSERT INTO task_reservations(
            reservation_id, workspace_orbit_dir, workspace_id, task_ids_json, files_json,
            actor, created_at, expires_at, scope, kind, mode
         ) VALUES (?1, ?2, 'ws_a', '[]', ?3, 'fixture', '2026-01-01T00:00:00+00:00',
                   '9999-01-01T00:00:00+00:00', 'files', ?4, 'hard')",
        rusqlite::params![reservation_id, ORBIT_DIR, files_json, kind],
    )
    .expect("seed reservation row");
}

fn stored_reservations(conn: &Connection) -> Vec<StoredReservation> {
    let mut stmt = conn
        .prepare(
            "SELECT reservation_id, kind, files_json, released_at
             FROM task_reservations ORDER BY reservation_id",
        )
        .expect("prepare reservation read");
    stmt.query_map([], |row| {
        Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
    })
    .expect("read reservations")
    .collect::<Result<_, _>>()
    .expect("decode reservations")
}

/// A database that held a lease and its notices migrates: the notice table
/// and its indexes go, every reservation row survives untouched, and the row
/// the lease left behind holds no path for any reservation reader.
#[test]
fn remove_path_leases_drops_notices_and_leaves_reservation_rows() {
    let dir = tempfile::tempdir().expect("fixture dir");
    let path = dir.path().join("orbit.db");
    let conn = Connection::open(&path).expect("open database");
    run_store_migrations(&conn, before_remove_path_leases(), None).expect("migrate to v114");
    seed_reservation(&conn, "reservation-1", "task_reservation", "[\"src/a.rs\"]");
    seed_reservation(&conn, "lease-1", "lease", "[\"src/b.rs\"]");
    conn.execute(
        "INSERT INTO lease_notices(workspace_id, workspace_orbit_dir, lease_id, kind,
                                   payload_json, event_key)
         VALUES ('ws_a', ?1, 'lease-1', 'overlap', '{}', 'reservation:reservation-1')",
        [ORBIT_DIR],
    )
    .expect("seed lease notice");
    let before = stored_reservations(&conn);

    run_store_migrations(&conn, MIGRATIONS, None).expect("run v115");
    assert_eq!(
        current_schema_version(&conn).expect("version"),
        SUPPORTED_SCHEMA_VERSION
    );
    assert!(!table_exists(&conn, "lease_notices").expect("table probe"));
    let notice_indexes: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE name LIKE 'lease_notices%'",
            [],
            |row| row.get(0),
        )
        .expect("count notice indexes");
    assert_eq!(notice_indexes, 0, "the table's indexes go with it");
    assert_eq!(stored_reservations(&conn), before);

    drop(conn);
    let store = Store::open_read_only(&path).expect("open migrated database");
    let active = store
        .inspect_active_task_reservations(ORBIT_DIR, Some("ws_a"))
        .expect("inspect active reservations");
    assert_eq!(
        active
            .iter()
            .map(|reservation| reservation.reservation_id.as_str())
            .collect::<Vec<_>>(),
        ["reservation-1"],
        "a row a lease left behind is not a task reservation"
    );
}
