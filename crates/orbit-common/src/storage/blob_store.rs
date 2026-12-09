//! Content-addressed blob store.
//!
//! Writes gzip-compressed bytes to `{root}/{hash[..2]}/{hash}` keyed by SHA-256
//! of the post-redaction content. Reads also accept plain legacy blobs.
//! Reusing an existing blob refreshes its mtime.
//!
//! Redaction runs at write time via [`redact_all`]; the stored bytes are
//! already safe, so read-side tooling does not need to re-apply it. Blob hashes
//! are computed from those post-redaction bytes.
//!
//! A store with a pending-publication root ([`BlobStore::with_pending_root`])
//! takes part in the audit blob sweep's protocol ([`super::blob_sweep`]): each
//! write records a pending marker before the blob is published, and a write
//! of content already stored refreshes the blob's mtime, so the sweep never
//! removes a blob between its write and the row that names it.

use flate2::Compression;
use flate2::bufread::MultiGzDecoder;
use flate2::write::GzEncoder;
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use super::blob_sweep;
use crate::fs::io::{atomic_write_private_bytes, create_private_dir_all};
use crate::security::redaction::redact_all;
use crate::security::release::sha256_hex;

/// Stores payloads by SHA-256 of their post-redaction bytes, with optional protection during audit
/// publication.
pub struct BlobStore {
    root: PathBuf,
    pending_root: Option<PathBuf>,
}

impl BlobStore {
    /// Select the blob root without creating it. Writes create missing directories, and pending
    /// markers are off until configured.
    pub fn new<P: Into<PathBuf>>(root: P) -> Self {
        Self {
            root: root.into(),
            pending_root: None,
        }
    }

    /// Record a pending-publication marker under `pending_root` for every
    /// write, until [`BlobStore::clear_published`] retires it.
    pub fn with_pending_root(mut self, pending_root: impl Into<PathBuf>) -> Self {
        self.pending_root = Some(pending_root.into());
        self
    }

    /// Return the directory under which the store shards hashes by their first two digits.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Redact, compress, and store the payload, returning its lower-case SHA-256
    /// reference. An existing matching blob is retained and its mtime refreshed.
    pub fn write(&self, content: &[u8]) -> io::Result<String> {
        let redacted = self.redact_for_storage(content);
        let hash = sha256_hex(&redacted);
        // The marker precedes the blob: the sweep rechecks it after moving a
        // blob aside, so it either sees this marker or this write sees the
        // blob gone and stores it again.
        if let Some(pending_root) = &self.pending_root {
            blob_sweep::mark_pending(pending_root, &hash)?;
        }
        let dir = self.root.join(&hash[..2]);
        create_private_dir_all(&dir)?;
        let path = dir.join(&hash);
        if !refresh_existing(&path, &redacted)? {
            let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
            encoder.write_all(&redacted)?;
            atomic_write_private_bytes(&path, &encoder.finish()?)?;
        }
        Ok(hash)
    }

    /// Retire the pending markers of every blob `published` names, once the
    /// row holding that text is durable. Best effort: a marker left behind is
    /// only swept late, never early.
    pub fn clear_published(&self, published: &str) {
        if let Some(pending_root) = &self.pending_root {
            blob_sweep::clear_pending(pending_root, published);
        }
    }

    /// Return the logical blob content after mandatory env/pattern redaction.
    pub fn redact_for_storage(&self, content: &[u8]) -> Vec<u8> {
        match std::str::from_utf8(content) {
            Ok(text) => redact_all(text).into_bytes(),
            Err(_) => {
                let lossy_text = String::from_utf8_lossy(content);
                redact_all(&lossy_text).into_bytes()
            }
        }
    }

    /// Read the decoded content for a lower-case SHA-256 reference. Reject
    /// malformed references before touching the filesystem.
    pub fn read(&self, sha256: &str) -> io::Result<Vec<u8>> {
        let mut bytes = Vec::new();
        open_blob(&self.blob_path(sha256)?)?.read_to_end(&mut bytes)?;
        Ok(bytes)
    }

    /// Read at most `max_bytes` from the blob, without loading the rest of
    /// the file. Callers that only need a preview window should use this
    /// instead of [`Self::read`].
    pub fn read_prefix(&self, sha256: &str, max_bytes: usize) -> io::Result<Vec<u8>> {
        let reader = open_blob(&self.blob_path(sha256)?)?;
        let mut buf = Vec::new();
        reader.take(max_bytes as u64).read_to_end(&mut buf)?;
        Ok(buf)
    }

    /// `{root}/{hash[..2]}/{hash}` for a stored reference.
    ///
    /// References come back from persisted audit rows, so anything other than
    /// a lowercase SHA-256 digest is refused rather than sliced mid-character
    /// or joined into a path outside the store.
    fn blob_path(&self, sha256: &str) -> io::Result<PathBuf> {
        let is_digest = orbit_types::identity::is_lower_sha256_hex(sha256);
        if !is_digest {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid blob reference '{sha256}'"),
            ));
        }
        Ok(self.root.join(&sha256[..2]).join(sha256))
    }
}

fn open_blob(path: &Path) -> io::Result<Box<dyn Read>> {
    let mut reader = BufReader::new(fs::File::open(path)?);
    // Legacy writes always produced UTF-8, even for invalid input bytes.
    // The gzip magic bytes cannot occur at the start of that text.
    if reader.fill_buf()?.starts_with(&[0x1f, 0x8b]) {
        Ok(Box::new(MultiGzDecoder::new(reader)))
    } else {
        Ok(Box::new(reader))
    }
}

/// Whether `path` already holds the expected content, refreshing its mtime when it
/// does: content-addressed writes share one file, and the sweep keeps a blob
/// touched inside its grace window.
fn refresh_existing(path: &Path, content: &[u8]) -> io::Result<bool> {
    match path_matches_content(path, content) {
        Ok(true) => {}
        Ok(false) => return Ok(false),
        // A write can replace a missing blob or repair a damaged gzip stream.
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound
                    | io::ErrorKind::InvalidInput
                    | io::ErrorKind::InvalidData
                    | io::ErrorKind::UnexpectedEof
            ) =>
        {
            return Ok(false);
        }
        Err(error) => return Err(error),
    }
    match fs::OpenOptions::new().append(true).open(path) {
        Ok(file) => {
            file.set_modified(SystemTime::now())?;
            Ok(true)
        }
        // The sweep moved it aside after the read: store it again.
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn path_matches_content(path: &Path, mut expected: &[u8]) -> io::Result<bool> {
    let mut reader = BufReader::new(open_blob(path)?);
    loop {
        let chunk = reader.fill_buf()?;
        if chunk.is_empty() {
            return Ok(expected.is_empty());
        }
        let Some(rest) = expected.strip_prefix(chunk) else {
            return Ok(false);
        };
        expected = rest;
        let consumed = chunk.len();
        reader.consume(consumed);
    }
}
