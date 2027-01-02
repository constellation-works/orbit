//! The owner record that proves a run created the worktree directory it may remove.

use orbit_common::OrbitError;
use orbit_common::security::token;
use std::io::Read;
use std::path::{Path, PathBuf};

use super::lifecycle::path_text;

const OWNER_RECORD_VERSION: &str = "resident-cycle-worktree-owner/v1";

const OWNER_RECORD_DIR: &str = "resident-cycle-worktree-owners";

pub(super) const OWNER_NONCE_FILE: &str = ".resident-cycle-owner";

const OWNER_RECORD_MAX_BYTES: usize = 1024;

const OWNER_NONCE_HEX_LEN: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DirectoryIdentity {
    dev: u64,
    ino: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct OwnerRecord {
    created: Option<DirectoryIdentity>,
    checkout: Option<DirectoryIdentity>,
    nonce_sha256: Option<String>,
}

pub(super) enum Ownership {
    Proven,
    Denied(String),
}

fn directory_identity(path: &Path) -> Result<Option<DirectoryIdentity>, std::io::Error> {
    let metadata = std::fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Ok(None);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok(Some(DirectoryIdentity {
            dev: metadata.dev(),
            ino: metadata.ino(),
        }))
    }
    #[cfg(not(unix))]
    {
        Ok(None)
    }
}

fn real_directory(path: &Path) -> bool {
    std::fs::symlink_metadata(path)
        .is_ok_and(|metadata| metadata.is_dir() && !metadata.file_type().is_symlink())
}

pub(super) fn ownership(state_dir: &Path, run_id: &str, path: &Path) -> Ownership {
    let record_path = owner_record_path(state_dir, run_id);
    match std::fs::symlink_metadata(&record_path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ownership::Denied("no owner record for this directory".to_string());
        }
        Err(error) => {
            return Ownership::Denied(format!("owner record could not be inspected: {error}"));
        }
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => {
            return Ownership::Denied("owner record is not a regular file".to_string());
        }
        Ok(_) => {}
    }
    let Some(bytes) = read_exact_limited(&record_path, OWNER_RECORD_MAX_BYTES) else {
        return Ownership::Denied("owner record could not be read".to_string());
    };
    let Ok(text) = std::str::from_utf8(&bytes) else {
        return Ownership::Denied("owner record is not utf-8".to_string());
    };
    let Some(record) = parse_owner_record(text) else {
        return Ownership::Denied(
            "owner record is not proof this run created the directory".to_string(),
        );
    };
    if record_matches(&record, path) {
        Ownership::Proven
    } else {
        Ownership::Denied("owner record does not match the directory".to_string())
    }
}

fn record_matches(record: &OwnerRecord, path: &Path) -> bool {
    let Ok(identity) = directory_identity(path) else {
        return false;
    };
    if record.checkout.is_some() || record.nonce_sha256.is_some() {
        let checkout_ok = match record.checkout {
            Some(expected) => identity == Some(expected),
            None => identity.is_none() && real_directory(path),
        };
        return checkout_ok && nonce_matches(path, record.nonce_sha256.as_deref());
    }
    match record.created {
        Some(expected) => identity == Some(expected),
        None => false,
    }
}

fn nonce_matches(worktree: &Path, expected: Option<&str>) -> bool {
    let Some(expected) = expected else {
        return false;
    };
    let orbit = worktree.join(".orbit");
    if !real_directory(&orbit) {
        return false;
    }
    let Some(bytes) = read_exact_limited(&orbit.join(OWNER_NONCE_FILE), OWNER_NONCE_HEX_LEN) else {
        return false;
    };
    if bytes.len() != OWNER_NONCE_HEX_LEN {
        return false;
    }
    blake3::hash(&bytes).to_hex().to_string() == expected
}

pub(super) fn record_created_directory(
    state_dir: &Path,
    run_id: &str,
    path: &Path,
) -> Result<(), OrbitError> {
    let Some(created) = directory_identity(path).map_err(|error| {
        OrbitError::Execution(format!(
            "inspect new cycle worktree {}: {error}",
            path_text(path)
        ))
    })?
    else {
        // No stable directory identity on this platform. Fallback deletion
        // stays unavailable until a checkout nonce is recorded; the empty
        // directory this attempt just created is not named as owned.
        return Ok(());
    };
    write_owner_record(
        state_dir,
        run_id,
        &OwnerRecord {
            created: Some(created),
            checkout: None,
            nonce_sha256: None,
        },
    )
}

pub(super) fn record_checkout_owner(
    state_dir: &Path,
    run_id: &str,
    path: &Path,
) -> Result<(), OrbitError> {
    let denied_root = path.join(".orbit");
    match std::fs::symlink_metadata(&denied_root) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            orbit_common::fs::io::create_private_dir(&denied_root).map_err(|error| {
                OrbitError::Execution(format!(
                    "prepare cycle worktree deny root {}: {error}",
                    path_text(&denied_root)
                ))
            })?;
        }
        Err(error) => {
            return Err(OrbitError::Execution(format!(
                "prepare cycle worktree deny root {}: {error}",
                path_text(&denied_root)
            )));
        }
        Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {}
        Ok(_) => {
            return Err(OrbitError::Execution(format!(
                "prepare cycle worktree deny root {}: not a directory",
                path_text(&denied_root)
            )));
        }
    }
    let nonce = random_nonce_hex()?;
    let nonce_path = denied_root.join(OWNER_NONCE_FILE);
    orbit_common::fs::io::write_new_private_text(&nonce_path, &nonce).map_err(|error| {
        OrbitError::Execution(format!(
            "record cycle worktree owner nonce {}: {error}",
            path_text(&nonce_path)
        ))
    })?;
    let read_back = read_exact_limited(&nonce_path, OWNER_NONCE_HEX_LEN).ok_or_else(|| {
        OrbitError::Execution(format!(
            "read cycle worktree owner nonce {}",
            path_text(&nonce_path)
        ))
    })?;
    if read_back.as_slice() != nonce.as_bytes() {
        return Err(OrbitError::Execution(format!(
            "cycle worktree owner nonce {} did not match what this run wrote",
            path_text(&nonce_path)
        )));
    }
    let identity = directory_identity(path).map_err(|error| {
        OrbitError::Execution(format!(
            "inspect cycle worktree {}: {error}",
            path_text(path)
        ))
    })?;
    let created = match read_record_file(&owner_record_path(state_dir, run_id)) {
        Some(record) => record.created,
        None => None,
    };
    write_owner_record(
        state_dir,
        run_id,
        &OwnerRecord {
            created,
            checkout: identity,
            nonce_sha256: Some(blake3::hash(&read_back).to_hex().to_string()),
        },
    )
}

pub(super) fn rollback_empty_created_directory(path: &Path) {
    let Ok(Some(identity)) = directory_identity(path) else {
        return;
    };
    if !directory_is_empty(path) {
        return;
    }
    // `remove_dir` fails when the directory gained contents after the
    // emptiness check, so a raced writer is left in place.
    if directory_identity(path).ok().flatten() != Some(identity) {
        return;
    }
    let _ = std::fs::remove_dir(path);
}

fn directory_is_empty(path: &Path) -> bool {
    std::fs::read_dir(path).is_ok_and(|mut entries| entries.next().is_none())
}

fn owner_record_path(state_dir: &Path, run_id: &str) -> PathBuf {
    state_dir.join(OWNER_RECORD_DIR).join(run_id)
}

fn write_owner_record(
    state_dir: &Path,
    run_id: &str,
    record: &OwnerRecord,
) -> Result<(), OrbitError> {
    let path = owner_record_path(state_dir, run_id);
    orbit_common::fs::io::atomic_write_private_text_no_follow(&path, &render_owner_record(record))
        .map_err(|error| {
            OrbitError::Execution(format!(
                "record resident cycle worktree owner {}: {error}",
                path_text(&path)
            ))
        })
}

pub(super) fn clear_owner_record(state_dir: &Path, run_id: &str) -> Result<(), OrbitError> {
    let path = owner_record_path(state_dir, run_id);
    orbit_common::fs::io::remove_path_if_exists(&path).map_err(|error| {
        OrbitError::Execution(format!(
            "clear resident cycle worktree owner record {}: {error}",
            path_text(&path)
        ))
    })
}

fn read_record_file(path: &Path) -> Option<OwnerRecord> {
    let bytes = read_exact_limited(path, OWNER_RECORD_MAX_BYTES)?;
    let text = std::str::from_utf8(&bytes).ok()?;
    parse_owner_record(text)
}

fn render_owner_record(record: &OwnerRecord) -> String {
    let mut lines = vec![OWNER_RECORD_VERSION.to_string()];
    if let Some(created) = record.created {
        lines.push(format!("created_dev={}", created.dev));
        lines.push(format!("created_ino={}", created.ino));
    }
    if let Some(checkout) = record.checkout {
        lines.push(format!("checkout_dev={}", checkout.dev));
        lines.push(format!("checkout_ino={}", checkout.ino));
    }
    if let Some(nonce) = &record.nonce_sha256 {
        lines.push(format!("nonce_sha256={nonce}"));
    }
    let mut text = lines.join("\n");
    text.push('\n');
    text
}

fn parse_owner_record(text: &str) -> Option<OwnerRecord> {
    let mut lines: Vec<&str> = text.split('\n').collect();
    if lines.last().copied() != Some("") {
        return None;
    }
    lines.pop();
    if lines.first().copied() != Some(OWNER_RECORD_VERSION) {
        return None;
    }
    let mut created_dev = None;
    let mut created_ino = None;
    let mut checkout_dev = None;
    let mut checkout_ino = None;
    let mut nonce_sha256 = None;
    for line in lines.into_iter().skip(1) {
        if line.is_empty() {
            return None;
        }
        let (key, value) = line.split_once('=')?;
        if value.is_empty() {
            return None;
        }
        match key {
            "created_dev" => assign_u64(&mut created_dev, value)?,
            "created_ino" => assign_u64(&mut created_ino, value)?,
            "checkout_dev" => assign_u64(&mut checkout_dev, value)?,
            "checkout_ino" => assign_u64(&mut checkout_ino, value)?,
            "nonce_sha256" => {
                if nonce_sha256.is_some() || !is_lowercase_hex(value, OWNER_NONCE_HEX_LEN) {
                    return None;
                }
                nonce_sha256 = Some(value.to_string());
            }
            _ => return None,
        }
    }
    let created = pair_identity(created_dev, created_ino)?;
    let checkout = pair_identity(checkout_dev, checkout_ino)?;
    if checkout.is_some() && nonce_sha256.is_none() {
        return None;
    }
    if checkout.is_none() && nonce_sha256.is_some() && created.is_some() {
        return None;
    }
    if created.is_none() && checkout.is_none() && nonce_sha256.is_none() {
        return None;
    }
    Some(OwnerRecord {
        created,
        checkout,
        nonce_sha256,
    })
}

fn assign_u64(slot: &mut Option<u64>, value: &str) -> Option<()> {
    if slot.is_some() {
        return None;
    }
    *slot = Some(value.parse().ok()?);
    Some(())
}

fn pair_identity(dev: Option<u64>, ino: Option<u64>) -> Option<Option<DirectoryIdentity>> {
    match (dev, ino) {
        (None, None) => Some(None),
        (Some(dev), Some(ino)) => Some(Some(DirectoryIdentity { dev, ino })),
        _ => None,
    }
}

fn is_lowercase_hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn random_nonce_hex() -> Result<String, OrbitError> {
    token::random_hex(32)
}

fn read_exact_limited(path: &Path, max: usize) -> Option<Vec<u8>> {
    let file = orbit_common::fs::io::open_read_only_no_follow(path).ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() || metadata.len() > max as u64 {
        return None;
    }
    let mut buf = Vec::new();
    file.take(u64::try_from(max).ok()?.saturating_add(1))
        .read_to_end(&mut buf)
        .ok()?;
    if buf.len() > max {
        return None;
    }
    Some(buf)
}
