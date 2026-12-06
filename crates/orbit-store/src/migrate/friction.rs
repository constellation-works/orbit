//! One-time import of each workspace's legacy
//! Markdown tree.
//!
//! The import is transactional and idempotent. Everything it does — the
//! discovery walk, every insert, and the completion marker — lives in one
//! transaction, so an interruption leaves the workspace exactly as it was and
//! the next open retries from scratch. A malformed record, a friction ID
//! claimed twice inside one source tree, an ID that does not match the file
//! holding it, or a discovered/handled count mismatch aborts that transaction
//! rather than importing a partial corpus.
//!
//! Legacy files are never modified or deleted: after the marker commits they
//! are read-only rollback evidence.

use orbit_common::storage::sqlite::{sqlite_error, sqlite_store_error};
use orbit_common::{OrbitError, StorageLayer};
use rusqlite::Connection;
use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};

use crate::FileStore;
use crate::driver::file::friction_store::LegacyFrictionDir;
use crate::{Store, Tx};

/// Shape of the import this binary knows how to produce and re-verify. A
/// marker recorded by a newer binary is refused rather than reinterpreted.
pub(super) const FRICTION_IMPORT_SCHEMA_VERSION: u32 = 1;

/// Outcome of importing one legacy source tree into one workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrictionImportReport {
    pub workspace_id: String,
    /// Canonical key for the imported source tree.
    pub source_key: String,
    /// Records discovered in the source tree.
    pub discovered: u64,
    /// Records this import inserted.
    pub imported: u64,
    /// Records skipped because SQLite already held that friction ID. SQLite is
    /// the live source after cutover, so it wins over a stale file copy.
    pub skipped_existing: u64,
    /// `true` when a previous run had already committed this source tree.
    pub already_complete: bool,
}

/// Import `source_root` into `workspace_id` unless a completion marker for
/// that pair already exists.
pub fn import_workspace_frictions(
    store: &Store,
    workspace_id: &str,
    source_root: &Path,
) -> Result<FrictionImportReport, OrbitError> {
    let source_key = source_key(source_root);
    if let Some(report) = completed_marker(store.read()?.connection(), workspace_id, &source_key)? {
        return Ok(report);
    }

    store.write(|tx| {
        let conn = tx.connection();
        // Re-check inside the writer transaction in case another process
        // completed the import after the observational fast path.
        if let Some(report) = completed_marker(conn, workspace_id, &source_key)? {
            return Ok(report);
        }
        let canonical_root = resolve_import_root(source_root)?;
        run_import(
            tx,
            workspace_id,
            source_root,
            canonical_root.as_deref(),
            &source_key,
        )
    })
}

/// Whether `source_root` holds legacy reports that no completed import of
/// `workspace_id` covers. Read-only: it never writes the marker. A corpus
/// this process cannot inspect counts as pending, since its size is unknown.
pub fn legacy_import_pending(
    store: &Store,
    workspace_id: &str,
    source_root: &Path,
) -> Result<bool, OrbitError> {
    let source_key = source_key(source_root);
    if completed_marker(store.read()?.connection(), workspace_id, &source_key)?.is_some() {
        return Ok(false);
    }
    let Ok(canonical_root) = resolve_import_root(source_root) else {
        return Ok(true);
    };
    let Some(corpus_root) = canonical_root else {
        return Ok(false);
    };
    let files = FileStore::new(LegacyFrictionDir { root: corpus_root });
    Ok(files
        .read()
        .friction()
        .paths()
        .map_or(true, |paths| !paths.is_empty()))
}

fn completed_marker(
    conn: &Connection,
    workspace_id: &str,
    source_key: &str,
) -> Result<Option<FrictionImportReport>, OrbitError> {
    let row = conn
        .query_row(
            "SELECT schema_version, record_count, imported_count FROM friction_import_state
             WHERE workspace_id = ?1 AND source_key = ?2",
            rusqlite::params![workspace_id, source_key],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            },
        )
        .map(Some)
        .or_else(|error| match error {
            rusqlite::Error::QueryReturnedNoRows => Ok(None),
            other => Err(sqlite_store_error(other)),
        })?;

    let Some((schema_version, record_count, imported_count)) = row else {
        return Ok(None);
    };
    if schema_version > i64::from(FRICTION_IMPORT_SCHEMA_VERSION) {
        return Err(OrbitError::Migration(format!(
            "friction import for workspace '{workspace_id}' was written by a newer Orbit \
             (import schema v{schema_version}, this binary supports \
             v{FRICTION_IMPORT_SCHEMA_VERSION}); upgrade before reading friction records"
        )));
    }
    Ok(Some(FrictionImportReport {
        workspace_id: workspace_id.to_string(),
        source_key: source_key.to_string(),
        discovered: record_count.max(0) as u64,
        imported: imported_count.max(0) as u64,
        skipped_existing: (record_count - imported_count).max(0) as u64,
        already_complete: true,
    }))
}

/// Resolve the legacy corpus root, following symlinks the same way
/// `Path::is_dir` does.
///
/// A missing or non-directory source is "nothing to import" (`Ok(None)`)
/// exactly as it is for the caller that reports `report.discovered == 0` —
/// not a hard error. Any other failure (permission denied on an ancestor, a
/// symlink loop, an I/O error) is propagated: committing a zero-record marker
/// for a corpus that is only temporarily unreadable would make the import
/// report complete and never retry once access returns.
fn resolve_import_root(source_root: &Path) -> Result<Option<PathBuf>, OrbitError> {
    let absent = |error: &io::Error| {
        matches!(
            error.kind(),
            io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
        )
    };
    let canonical_root = match std::fs::canonicalize(source_root) {
        Ok(root) => root,
        Err(error) if absent(&error) => return Ok(None),
        Err(error) => {
            return Err(OrbitError::Io(format!(
                "resolve friction corpus root {}: {error}",
                source_root.display()
            )));
        }
    };
    match std::fs::metadata(&canonical_root) {
        Ok(metadata) if metadata.is_dir() => Ok(Some(canonical_root)),
        Ok(_) => Ok(None),
        Err(error) if absent(&error) => Ok(None),
        Err(error) => Err(OrbitError::Io(format!(
            "inspect friction corpus root {}: {error}",
            canonical_root.display()
        ))),
    }
}

fn run_import(
    tx: &Tx<'_>,
    workspace_id: &str,
    source_root: &Path,
    canonical_root: Option<&Path>,
    source_key: &str,
) -> Result<FrictionImportReport, OrbitError> {
    let conn = tx.connection();
    let records = tx.friction();
    // A resolved root is kept so every record location below is checked
    // against the same canonical path the walk used.
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut imported = 0u64;
    let mut skipped_existing = 0u64;

    // Streamed one record at a time. Only the IDs used to detect collisions
    // and the paths discovered in this tree stay resident.
    let mut discovered = 0;
    if let Some(corpus_root) = canonical_root {
        let files = FileStore::new(LegacyFrictionDir {
            root: corpus_root.to_path_buf(),
        });
        let snapshot = files.read();
        let legacy = snapshot.friction();
        let paths = legacy.paths()?;
        discovered = paths.len() as u64;
        for path in &paths {
            let stored = legacy.get(path)?;
            let record = stored.record;
            let (month, seq) = split_friction_id(&record.id).ok_or_else(|| {
                OrbitError::Store(format!(
                    "friction record '{}' declares malformed id '{}'",
                    path.display(),
                    record.id
                ))
            })?;
            verify_record_location(path, corpus_root, &month, seq, &record.id)?;
            if !seen.insert(record.id.clone()) {
                return Err(OrbitError::Store(format!(
                    "friction id '{}' is claimed twice in source tree '{}' (at '{}')",
                    record.id,
                    source_root.display(),
                    path.display()
                )));
            }
            if records.contains(workspace_id, &record.id)? {
                skipped_existing += 1;
                continue;
            }
            records.put(
                workspace_id,
                &record,
                &month,
                seq,
                Some(&path.to_string_lossy()),
            )?;
            imported += 1;
        }
    }

    if imported + skipped_existing != discovered {
        return Err(OrbitError::Store(format!(
            "friction import for workspace '{workspace_id}' handled {} of {discovered} \
             discovered records",
            imported + skipped_existing
        )));
    }

    conn.execute(
        "INSERT INTO friction_import_state
             (workspace_id, source_key, record_count, imported_count, schema_version, completed_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        rusqlite::params![
            workspace_id,
            source_key,
            discovered as i64,
            imported as i64,
            i64::from(FRICTION_IMPORT_SCHEMA_VERSION),
            crate::now_string(),
        ],
    )
    .map_err(|error| {
        sqlite_error(
            StorageLayer::Store,
            &error,
            format!("record friction import completion: {error}"),
        )
    })?;

    if discovered > 0 {
        orbit_common::tracing::info!(
            target: "orbit.store.friction",
            workspace_id,
            discovered,
            imported,
            skipped_existing,
            "imported legacy friction records into SQLite",
        );
    }

    Ok(FrictionImportReport {
        workspace_id: workspace_id.to_string(),
        source_key: source_key.to_string(),
        discovered,
        imported,
        skipped_existing,
        already_complete: false,
    })
}

/// The legacy layout addressed a record by its ID, so a record filed under a
/// path its ID does not resolve to was unreachable through `friction show`.
/// Importing it silently would change which record an ID refers to.
///
/// `corpus_root` must be the same canonical root `friction_record_paths`
/// walked to produce `path`; comparing against the caller's raw, possibly
/// symlinked `source_root` would report every record as misfiled.
fn verify_record_location(
    path: &Path,
    corpus_root: &Path,
    month: &str,
    seq: u32,
    id: &str,
) -> Result<(), OrbitError> {
    let expected = corpus_root.join(month).join(format!("F{seq:03}.md"));
    if path != expected {
        return Err(OrbitError::Store(format!(
            "friction record '{}' declares id '{id}', which addresses '{}'",
            path.display(),
            expected.display()
        )));
    }
    Ok(())
}

/// Splits `F<YYYY-MM>-<NNN>` into its month and counter parts.
fn split_friction_id(id: &str) -> Option<(String, u32)> {
    orbit_types::identity::validate_friction_id(id).ok()?;
    let month = id.get(1..8)?.to_string();
    let seq = id.get(9..12)?.parse::<u32>().ok()?;
    (seq > 0).then_some((month, seq))
}

fn source_key(source_root: &Path) -> String {
    std::fs::canonicalize(source_root)
        .unwrap_or_else(|_| source_root.to_path_buf())
        .to_string_lossy()
        .into_owned()
}

/// Run the explicit, idempotent legacy friction import. A read-only store
/// skips the import; the next writable open performs it. Once this store
/// handle has observed a completed import for `(workspace_id, files_root)`,
/// later reads skip the `friction_import_state` check.
///
/// Returns `true` when the partition's rows cover its legacy corpus, and
/// `false` when legacy reports exist that this handle could not import, so a
/// read over the partition would undercount.
pub fn prepare_workspace_frictions(
    store: &crate::Store,
    workspace_id: &str,
    files_root: &std::path::Path,
) -> Result<bool, orbit_common::OrbitError> {
    // A store that cannot write can never persist the import, so attempting it
    // would only repeat a doomed write transaction (and its warning) on every
    // open. The next writable open imports and persists it.
    let imported = !store.is_read_only()
        && store.prepare_friction_workspace_once(workspace_id, files_root, || {
            let _span = orbit_common::tracing::trace_span!(
                target: "orbit.store.friction_import_check",
                "friction_import_check"
            )
            .entered();
            match import_workspace_frictions(store, workspace_id, files_root) {
                Ok(_) => Ok(true),
                Err(error) if error.is_readonly_or_access_failure() => {
                    orbit_common::tracing::warn!(
                        target: "orbit.store.friction",
                        workspace_id,
                        root = %files_root.display(),
                        error = %error,
                        "skipped incidental legacy-friction import persistence"
                    );
                    Ok(false)
                }
                Err(error) => Err(error),
            }
        })?;
    if imported {
        return Ok(true);
    }
    Ok(!crate::migrate::friction::legacy_import_pending(
        store,
        workspace_id,
        files_root,
    )?)
}
