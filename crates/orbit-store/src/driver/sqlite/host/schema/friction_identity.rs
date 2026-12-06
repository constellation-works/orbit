use orbit_common::OrbitError;
use orbit_common::storage::sqlite::sqlite_store_error;
use rusqlite::Connection;

/// v99: One allocator per host database. Each row reserves a canonical ID
/// and doubles as the permanent alias for the original legacy key.
pub(super) fn apply_friction_identity(conn: &Connection) -> Result<(), OrbitError> {
    conn.execute_batch(
        "
        CREATE TABLE friction_identity (
            sequence     INTEGER PRIMARY KEY AUTOINCREMENT CHECK (sequence > 0),
            canonical_id TEXT GENERATED ALWAYS AS (printf('FR-%04d', sequence)) VIRTUAL UNIQUE,
            workspace_id TEXT NOT NULL,
            friction_id  TEXT NOT NULL,
            UNIQUE (workspace_id, friction_id),
            FOREIGN KEY (workspace_id, friction_id)
                REFERENCES friction_records (workspace_id, friction_id)
                ON UPDATE RESTRICT ON DELETE RESTRICT
        );

        CREATE TRIGGER friction_identity_on_insert
        AFTER INSERT ON friction_records
        WHEN NOT EXISTS (
            SELECT 1 FROM friction_identity
            WHERE workspace_id = NEW.workspace_id AND friction_id = NEW.friction_id
        )
        BEGIN
            INSERT INTO friction_identity (workspace_id, friction_id)
            VALUES (NEW.workspace_id, NEW.friction_id);
        END;

        CREATE TRIGGER friction_identity_on_update
        AFTER UPDATE ON friction_records
        WHEN NOT EXISTS (
            SELECT 1 FROM friction_identity
            WHERE workspace_id = NEW.workspace_id AND friction_id = NEW.friction_id
        )
        BEGIN
            INSERT INTO friction_identity (workspace_id, friction_id)
            VALUES (NEW.workspace_id, NEW.friction_id);
        END;
        ",
    )
    .map_err(sqlite_store_error)
}
