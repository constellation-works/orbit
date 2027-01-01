//! Open recovery sources and match their verified bytes against missing blobs.

#[cfg(not(unix))]
mod non_unix;
#[cfg(unix)]
mod unix;

use orbit_common::OrbitError;
use orbit_common::security::release::sha256_hex;
use std::collections::{BTreeMap, BTreeSet};
#[cfg(unix)]
use std::fs::File;
#[cfg(unix)]
use std::io::Read;
use std::path::PathBuf;

/// One verified local source file whose bytes were read once via `O_NOFOLLOW`
/// from a kernel-pinned descriptor and hashed in memory.
pub(super) struct VerifiedSourceBlob {
    pub(super) display_path: String,
    pub(super) bytes: Vec<u8>,
}

pub(super) struct SourceScanResult {
    pub(super) matched: BTreeMap<(u64, String), VerifiedSourceBlob>,
    pub(super) mismatches: Vec<String>,
}

#[cfg(unix)]
pub(super) enum OpenedSource {
    File {
        display_path: String,
        file: File,
    },
    Directory {
        display_root: PathBuf,
        dir_fd: std::os::fd::OwnedFd,
    },
}

#[cfg(not(unix))]
pub(super) enum OpenedSource {
    File {
        display_path: String,
        canonical_path: PathBuf,
    },
    Directory {
        files: Vec<(String, PathBuf, u64)>,
    },
}

pub(super) fn open_validated_sources(paths: &[PathBuf]) -> Result<Vec<OpenedSource>, OrbitError> {
    #[cfg(unix)]
    {
        paths
            .iter()
            .map(|raw| unix::open_source_no_follow(raw))
            .collect()
    }
    #[cfg(not(unix))]
    {
        non_unix::validate_source_paths(paths)
    }
}

pub(super) fn scan_verified_sources(
    sources: Vec<OpenedSource>,
    needed_keys: &BTreeSet<(u64, String)>,
    expected_blob_names: &BTreeMap<String, BTreeSet<(u64, String)>>,
    has_missing_targets: bool,
) -> Result<SourceScanResult, OrbitError> {
    let needed_sizes: BTreeSet<u64> = needed_keys.iter().map(|(size, _)| *size).collect();
    let mut matched: BTreeMap<(u64, String), VerifiedSourceBlob> = BTreeMap::new();
    let mut mismatches = Vec::new();

    for source in sources {
        match source {
            #[cfg(unix)]
            OpenedSource::File {
                display_path,
                mut file,
            } => {
                let mut bytes = Vec::new();
                file.read_to_end(&mut bytes).map_err(|err| {
                    OrbitError::Io(format!("read source file '{display_path}': {err}"))
                })?;
                record_explicit_file_scan(
                    &display_path,
                    bytes,
                    needed_keys,
                    has_missing_targets,
                    &mut matched,
                    &mut mismatches,
                );
            }
            #[cfg(unix)]
            OpenedSource::Directory {
                display_root,
                dir_fd,
            } => {
                let targets = unix::DirScanTargets {
                    display_root: &display_root,
                    needed_keys,
                    needed_sizes: &needed_sizes,
                    expected_blob_names,
                };
                unix::scan_source_dir_fd(
                    &display_root,
                    &dir_fd,
                    &targets,
                    &mut matched,
                    &mut mismatches,
                )?;
            }
            #[cfg(not(unix))]
            OpenedSource::File {
                display_path,
                canonical_path,
            } => {
                let bytes = non_unix::read_source_file_no_follow(&canonical_path)?;
                record_explicit_file_scan(
                    &display_path,
                    bytes,
                    needed_keys,
                    has_missing_targets,
                    &mut matched,
                    &mut mismatches,
                );
            }
            #[cfg(not(unix))]
            OpenedSource::Directory { files } => {
                for (display_path, canonical_path, file_size) in files {
                    let named_targets = canonical_path
                        .file_name()
                        .and_then(|value| value.to_str())
                        .and_then(|name| expected_blob_names.get(name));
                    if !needed_sizes.contains(&file_size) && named_targets.is_none() {
                        continue;
                    }
                    let bytes = non_unix::read_source_file_no_follow(&canonical_path)?;
                    record_dir_file_scan(
                        &display_path,
                        bytes,
                        needed_keys,
                        named_targets,
                        &mut matched,
                        &mut mismatches,
                    );
                }
            }
        }
    }

    Ok(SourceScanResult {
        matched,
        mismatches,
    })
}

fn record_explicit_file_scan(
    display_path: &str,
    bytes: Vec<u8>,
    needed_keys: &BTreeSet<(u64, String)>,
    has_missing_targets: bool,
    matched: &mut BTreeMap<(u64, String), VerifiedSourceBlob>,
    mismatches: &mut Vec<String>,
) {
    let len = bytes.len() as u64;
    let digest = sha256_hex(&bytes);
    let key = (len, digest.clone());
    if needed_keys.contains(&key) {
        matched.entry(key).or_insert(VerifiedSourceBlob {
            display_path: display_path.to_string(),
            bytes,
        });
    } else if has_missing_targets {
        mismatches.push(format!(
            "source file '{display_path}' ({len} bytes, sha256={digest}) does not match any \
             missing artifact blob's expected SHA-256 and byte size"
        ));
    }
}

fn record_dir_file_scan(
    display_path: &str,
    bytes: Vec<u8>,
    needed_keys: &BTreeSet<(u64, String)>,
    named_targets: Option<&BTreeSet<(u64, String)>>,
    matched: &mut BTreeMap<(u64, String), VerifiedSourceBlob>,
    mismatches: &mut Vec<String>,
) {
    let len = bytes.len() as u64;
    let digest = sha256_hex(&bytes);
    let key = (len, digest.clone());
    if needed_keys.contains(&key) {
        matched.entry(key).or_insert(VerifiedSourceBlob {
            display_path: display_path.to_string(),
            bytes,
        });
    } else if let Some(expected_set) = named_targets {
        let expected_summary = expected_set
            .iter()
            .map(|(size, sha)| format!("{size} bytes, sha256={sha}"))
            .collect::<Vec<_>>()
            .join(" or ");
        mismatches.push(format!(
            "source file '{display_path}' ({len} bytes, sha256={digest}) does not match expected \
             {expected_summary}"
        ));
    }
}
